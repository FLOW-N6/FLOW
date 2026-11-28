<#
.SYNOPSIS
  Checks acquisition from the running Windows system (ADR 0061, 0063) on a real machine.

.DESCRIPTION
  Needs a PowerShell "Run as administrator" and a target on a DIFFERENT disk than C:
  (e.g. a USB stick D:). It only reads; writes go exclusively to -Out.

  Usage (in the folder with flowN6.exe, or with -Flow):
    powershell -ExecutionPolicy Bypass -File windows-live-test.ps1 -Out D:\flow-live-test [-Flow .\flowN6.exe] [-Volume C:]

  Steps (each is recorded as OK/FAILED in summary.txt, output in separate files):
    1. Device list (tree, spanned volumes, system flags)
    2. Browse locked registry hives raw (Windows\System32\config)
    3. Logical acquisition of hives + NTUSER.DAT of the logged-on user (raw)
    4. The same from a shadow copy (--snapshot); afterwards no new shadow copy may remain
    5. A target on the acquired volume must be rejected
    6. ZIP container
    7. Volatile data (flowN6 live volatile)
    8. Memory (flowN6 live memory) – only with WinPmem next to flowN6.exe, otherwise the expected hint
  Afterwards please send back the folders under -Out (summary.txt and *.log are usually enough).
#>
param(
    [Parameter(Mandatory = $true)][string]$Out,
    [string]$Flow = ".\flowN6.exe",
    [string]$Volume = "C:"
)

$ErrorActionPreference = 'Continue'
# flowN6 writes UTF-8; otherwise non-ASCII characters end up as „├╝“ in the logs.
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Please start in a PowerShell "Run as administrator".'
}
if (-not (Test-Path $Flow)) {
    # Otherwise look next to the script or in the repo's build folders.
    $repo = Split-Path $PSScriptRoot -Parent
    $found = @(
        (Join-Path $PSScriptRoot 'flowN6.exe'),
        (Join-Path $repo 'target\xwin\x86_64-pc-windows-gnu\release\flowN6.exe'),
        (Join-Path $repo 'target\x86_64-pc-windows-gnu\release\flowN6.exe'),
        (Join-Path $repo 'target\release\flowN6.exe')
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $found) { throw "flowN6.exe not found: $Flow (parameter -Flow)" }
    $Flow = $found
}
$Flow = (Resolve-Path $Flow).Path
$letter = $Volume.TrimEnd('\').TrimEnd(':')
if ((Split-Path -Qualifier (Resolve-Path -Path (Split-Path $Out -Parent)).Path).TrimEnd(':') -eq $letter) {
    throw "-Out is on $Volume – please choose a target on a different disk."
}
if (Test-Path $Out) { throw "$Out already exists – please give a new folder." }
New-Item -ItemType Directory -Path $Out | Out-Null
$summary = Join-Path $Out 'summary.txt'
$dev = "\\.\$($letter):"

function Step([string]$name, [string[]]$argv, [int[]]$okCodes = @(0), [string]$expect = '') {
    $log = Join-Path $Out ("{0}.log" -f ($name -replace '[^\w-]', '_'))
    $t0 = Get-Date
    & $Flow @argv *> $log
    $code = $LASTEXITCODE
    $text = Get-Content $log -Raw -ErrorAction SilentlyContinue
    $ok = $okCodes -contains $code
    if ($ok -and $expect) { $ok = $text -match $expect }
    $state = if ($ok) { 'OK    ' } else { 'FAILED' }
    $line = "{0}  {1,-34} Exit {2,3}  {3:n1} s" -f $state, $name, $code, ((Get-Date) - $t0).TotalSeconds
    Write-Host $line
    Add-Content $summary $line
    return $ok
}

Add-Content $summary ("FLOW live test {0:u} on {1} ({2})" -f (Get-Date), $env:COMPUTERNAME, (& $Flow --version 2>$null))
Add-Content $summary ''

$shadowsBefore = @(Get-CimInstance Win32_ShadowCopy).Count

Step '1-devices' @('image', 'devices') | Out-Null
Step '1-devices-json' @('--json', 'image', 'devices') | Out-Null
Step '2-browse-config' @('image', 'browse', $dev, 'Windows/System32/config') -expect 'SYSTEM' | Out-Null
# Versions (ADR 0064): read shadow copies, show the versions of the SYSTEM hive and acquire the hive
# logically with all versions (paths [deleted]/vss-<n>/… in the container).
Step '2b-versions-system' @('image', 'browse', $dev, 'Windows/System32/config/SYSTEM', '--versions') -expect 'today' | Out-Null
Step '2c-browse-with-snapshots' @('image', 'browse', $dev, 'Windows/System32/config', '--snapshots') -expect 'SYSTEM' | Out-Null
Step '2d-logical-all-versions' @('image', 'create', $dev, '--select', 'Windows/System32/config/SYSTEM', '-o', (Join-Path $Out 'L0-versions')) -expect 'hashes match' | Out-Null
$user = $env:USERNAME
$sel = @('--select', 'Windows/System32/config/SYSTEM', '--select', 'Windows/System32/config/SOFTWARE', '--select', 'Windows/System32/config/SAM', '--select', "Users/$user/NTUSER.DAT")
Step '3-logical-raw' (@('image', 'create', $dev) + $sel + @('-o', (Join-Path $Out 'L1-raw'), '--mount', "$($letter):\")) | Out-Null
Step '4-logical-snapshot' (@('image', 'create', $dev) + $sel + @('-o', (Join-Path $Out 'L2-vss'), '--snapshot')) | Out-Null
$shadowsAfter = @(Get-CimInstance Win32_ShadowCopy).Count
$line = if ($shadowsAfter -le $shadowsBefore) { "OK      4b-shadow-copy-removed" } else { "FAILED  4b-shadow-copy-removed ($shadowsBefore → $shadowsAfter)" }
Write-Host $line; Add-Content $summary $line
# Target on the acquired volume: must abort with exit 1 and a hint.
Step '5-target-on-source' @('image', 'create', $dev, '--select', 'Windows/System32/config/SYSTEM', '-o', "$($letter):\flow-live-test-must-not-exist\L3") -okCodes @(1) -expect 'same disk' | Out-Null
Step '6-logical-zip' (@('image', 'create', $dev) + $sel + @('-o', (Join-Path $Out 'L4-zip'), '--format', 'zip')) | Out-Null
Step '7-volatile' @('live', 'volatile', '-o', (Join-Path $Out 'volatile')) | Out-Null
$pmem = Get-ChildItem -Path (Split-Path $Flow) -Filter 'winpmem*.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
if ($pmem) {
    Step '8-memory' @('live', 'memory', '-o', (Join-Path $Out 'ram'), '--format', 'raw') | Out-Null
} else {
    Step '8-memory-without-winpmem' @('live', 'memory', '-o', (Join-Path $Out 'ram')) -okCodes @(1) -expect 'WinPmem' | Out-Null
}

Add-Content $summary ''
Add-Content $summary 'Reports:'
Get-ChildItem $Out -Recurse -Filter '*.acquire.txt' | ForEach-Object { Add-Content $summary ("  " + $_.FullName) }
Write-Host ''
Write-Host "Done. Summary: $summary"
