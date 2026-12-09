<#
.SYNOPSIS
  Starts FLOW in the browser on Windows: the start page with Create disk image, New case,
  Open case and Find new artefacts (flowN6 view --app flow, 127.0.0.1 only).

.DESCRIPTION
  Windows counterpart of tools/start-flow.sh and tools/start-view.sh, without Git Bash.
  Rebuilds the frontend if it is missing or its sources changed, builds or updates the CLI
  (cargo build --release; a no-op if nothing changed) and starts it. Stop with Ctrl+C.

  Usage (or double-click start-flow.cmd in the repository root):
    powershell -ExecutionPolicy Bypass -File tools\start-flow.ps1
    powershell -ExecutionPolicy Bypass -File tools\start-flow.ps1 --port 8080
    powershell -ExecutionPolicy Bypass -File tools\start-flow.ps1 --no-open

  Further arguments are passed unchanged to `flowN6 view`.
#>
# ASCII only: Windows PowerShell 5.1 reads scripts without a BOM in the ANSI code page.
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
# No Set-Location for the start itself: relative arguments (--image, --catalog) refer to the
# caller's folder. Builds run in Push-Location blocks.

function Invoke-Checked {
  param([string]$Dir, [scriptblock]$Block)
  Push-Location $Dir
  try {
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "Command failed in ${Dir} (exit code $LASTEXITCODE)." }
  } finally {
    Pop-Location
  }
}

# Rebuild the frontend if it is missing or the sources are newer than the last build.
$web = Join-Path $Root 'web'
$index = Join-Path $web 'dist\index.html'
$stale = -not (Test-Path $index)
if (-not $stale) {
  $built = (Get-Item $index).LastWriteTimeUtc
  $sources = @(Get-ChildItem (Join-Path $web 'src') -Recurse -File) +
             @(Get-Item (Join-Path $web 'index.html'), (Join-Path $web 'package.json'))
  $stale = [bool]($sources | Where-Object { $_.LastWriteTimeUtc -gt $built } | Select-Object -First 1)
}
if ($stale) {
  Write-Host '> Frontend is not up to date, building web\dist ...'
  if (-not (Test-Path (Join-Path $web 'node_modules'))) {
    Invoke-Checked $web { npm ci }
  }
  Invoke-Checked $web { npm run build }
}

# Build or update the CLI (a no-op if nothing changed).
$exe = Join-Path $Root 'target\release\flowN6.exe'
if (Get-Command cargo -ErrorAction SilentlyContinue) {
  Write-Host '> Building flowN6 (cargo build --release; can take a few minutes after code changes) ...'
  Invoke-Checked $Root { cargo build --release -q -p flown6-cli }
} elseif (-not (Test-Path $exe)) {
  Write-Error 'target\release\flowN6.exe is missing and cargo is not installed.'
  exit 1
}

if (-not $env:FLOWN6_CATALOG) { $env:FLOWN6_CATALOG = Join-Path $Root 'catalog' }

Write-Host '> Starting FLOW (the URL follows below; if no browser opens, open it manually; Ctrl+C to stop)'
& $exe view --app flow @args
exit $LASTEXITCODE
