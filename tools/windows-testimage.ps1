<#
.SYNOPSIS
  Creates a test image with files deleted by Windows (ADR 0028): NTFS, FAT32 and exFAT in
  one VHD file, plus recycle bin, change journal ($UsnJrnl) and shadow copies.

.DESCRIPTION
  Needs a PowerShell "Run as administrator" (diskpart, shadow copies). All contents are
  synthetic. Next to the VHD, expected.json is written with everything the reader should find
  (path, size, SHA-256, kind of deletion).

  Usage:
    powershell -ExecutionPolicy Bypass -File windows-testimage.ps1 [-Out C:\flow-testimage]

  Then in FLOW or on the command line:
    flowN6 run --image C:\flow-testimage\flow-deleted.vhd --catalog catalog --out case.db --carve-fragments

  Steps per volume:
    1. Create files (text, PNG, large binary file, subfolder), flush to disk.
    2. NTFS: create change journal, shadow copy 1.
    3. Delete: permanently (del), to the recycle bin, whole folder; delete one file and then
       overwrite its space with a filler file.
    4. NTFS: shadow copy 2, then further deletions.
  The shadow copies remain in the image (they live on the volume itself).
#>
param(
    [string]$Out = "$env:SystemDrive\flow-testimage",
    [int]$SizeMB = 3072
)

$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Please start in a PowerShell "Run as administrator".'
}

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$vhd = Join-Path $Out 'flow-deleted.vhd'

function Invoke-Diskpart([string[]]$lines) {
    $f = [IO.Path]::GetTempFileName()
    Set-Content -Path $f -Value $lines -Encoding ASCII
    $o = & diskpart /s $f 2>&1
    Remove-Item $f
    if ($LASTEXITCODE -ne 0) { throw "diskpart: $($o -join "`n")" }
    return $o
}

# An aborted earlier run: detach the VHD and create it anew (only this script's VHD).
if (Test-Path $vhd) {
    Write-Host "Existing $vhd from an earlier run is being detached and replaced ..."
    try { Dismount-DiskImage -ImagePath $vhd -ErrorAction Stop | Out-Null } catch {}
    Remove-Item $vhd -Force
    Remove-Item (Join-Path $Out 'expected.json') -Force -ErrorAction SilentlyContinue
}

# Three free drive letters.
$free = [char[]](71..90) | Where-Object { -not (Test-Path "$($_):\") } | Select-Object -First 3
if ($free.Count -lt 3) { throw 'No three free drive letters.' }
$ntfs, $fat, $exfat = $free
$fatMB = 400
$ntfsMB = $SizeMB - 2 * $fatMB - 16

Write-Host "Creating VHD: $vhd ($SizeMB MB, fixed) ..."
Invoke-Diskpart @(
    "create vdisk file=`"$vhd`" maximum=$SizeMB type=fixed",
    "select vdisk file=`"$vhd`"",
    'attach vdisk',
    'convert mbr',
    "create partition primary size=$ntfsMB",
    'format fs=ntfs label=FLOWNTFS quick',
    "assign letter=$ntfs",
    "create partition primary size=$fatMB",
    'format fs=fat32 label=FLOWFAT quick',
    "assign letter=$fat",
    'create partition primary',
    'format fs=exfat label=FLOWEXFAT quick',
    "assign letter=$exfat"
) | Out-Null

$expected = [ordered]@{ created = (Get-Date).ToUniversalTime().ToString('o'); volumes = @() }
$sha = [Security.Cryptography.SHA256]::Create()
function Get-Sha([string]$p) {
    $s = [IO.File]::OpenRead($p)
    try { return -join ($sha.ComputeHash($s) | ForEach-Object { $_.ToString('x2') }) } finally { $s.Dispose() }
}

Add-Type -AssemblyName System.Drawing
function New-Png([string]$path, [int]$seed) {
    $bmp = New-Object Drawing.Bitmap 640, 480
    $g = [Drawing.Graphics]::FromImage($bmp)
    $rnd = New-Object Random $seed
    $g.Clear([Drawing.Color]::FromArgb($rnd.Next(256), $rnd.Next(256), $rnd.Next(256)))
    for ($i = 0; $i -lt 200; $i++) {
        $pen = New-Object Drawing.Pen ([Drawing.Color]::FromArgb($rnd.Next(256), $rnd.Next(256), $rnd.Next(256))), 3
        $g.DrawLine($pen, $rnd.Next(640), $rnd.Next(480), $rnd.Next(640), $rnd.Next(480))
    }
    $g.DrawString("FLOW Testbild $seed", (New-Object Drawing.Font 'Arial', 28), [Drawing.Brushes]::White, 20, 20)
    $g.Dispose()
    $bmp.Save($path, [Drawing.Imaging.ImageFormat]::Png)
    $jpg = [IO.Path]::ChangeExtension($path, '.jpg')
    $bmp.Save($jpg, [Drawing.Imaging.ImageFormat]::Jpeg)
    $bmp.Dispose()
}
function New-Bin([string]$path, [int]$bytes, [int]$seed) {
    $b = New-Object byte[] $bytes
    (New-Object Random $seed).NextBytes($b)
    [IO.File]::WriteAllBytes($path, $b)
}
function Sync-Volume([string]$letter) {
    # Flush the volume's write cache to disk (Windows 8 and later).
    try { Write-VolumeCache -DriveLetter $letter -ErrorAction Stop } catch {
        Write-Warning "Write cache of $($letter): not flushed: $_"
    }
}
function Remove-ToRecycleBin([string]$path) {
    Add-Type -AssemblyName Microsoft.VisualBasic
    [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($path, 'OnlyErrorDialogs', 'SendToRecycleBin')
}
function New-Shadow([string]$letter) {
    $r = (Get-WmiObject -List Win32_ShadowCopy).Create("$($letter):\", 'ClientAccessible')
    if ($r.ReturnValue -ne 0) { Write-Warning "Shadow copy failed (code $($r.ReturnValue))"; return $null }
    return $r.ShadowID
}

$seed = 100
foreach ($v in @(@{ L = $ntfs; Fs = 'ntfs' }, @{ L = $fat; Fs = 'fat32' }, @{ L = $exfat; Fs = 'exfat' })) {
    $l = $v.L; $root = "$($l):\"
    Write-Host "Filling volume $root ($($v.Fs)) ..."
    New-Item -ItemType Directory -Force -Path "${root}keep", "${root}gone", "${root}trash\sub", "${root}bin" | Out-Null
    Set-Content "${root}keep\keep.txt" 'Diese Datei bleibt.'
    New-Png "${root}keep\keep.png" ($seed++)
    Set-Content "${root}gone\small.txt" 'kleine geloeschte Datei (auf NTFS resident)'
    Set-Content "${root}gone\a_deleted_document_with_a_long_name.txt" ('Zeile mit Text. ' * 400)
    New-Png "${root}gone\picture.png" ($seed++)
    New-Bin "${root}gone\big.bin" (5MB) ($seed++)
    New-Bin "${root}gone\over.bin" (4MB) ($seed++)
    Set-Content "${root}trash\note.txt" 'im geloeschten Ordner'
    New-Png "${root}trash\sub\inner.png" ($seed++)
    Set-Content "${root}bin\recycled.txt" 'in den Papierkorb verschoben'
    New-Png "${root}bin\recycled.png" ($seed++)
    Set-Content "${root}gone\late.txt" 'nach der zweiten Schattenkopie geloescht'
    if ($v.Fs -eq 'ntfs') {
        Set-Content -Path "${root}gone\small.txt" -Stream 'note' -Value 'alternativer Datenstrom'
        & fsutil usn createjournal m=33554432 a=4194304 "$($l):" | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Warning 'Change journal ($UsnJrnl) could not be created.' }
    }
    Sync-Volume $l

    $all = Get-ChildItem -Recurse -File $root -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch 'System Volume Information|\$RECYCLE' }
    $state = @{}
    foreach ($f in $all) { $state[$f.FullName.Substring(3)] = @{ size = $f.Length; sha256 = (Get-Sha $f.FullName) } }

    $shadows = @()
    if ($v.Fs -eq 'ntfs') { $s = New-Shadow $l; if ($s) { $shadows += $s } }

    # Delete.
    $fate = @{}
    foreach ($rel in 'gone\small.txt', 'gone\a_deleted_document_with_a_long_name.txt', 'gone\picture.png', 'gone\picture.jpg', 'gone\big.bin') {
        Remove-Item "$root$rel" -Force; $fate[$rel] = 'deleted'
    }
    Remove-Item "${root}trash" -Recurse -Force
    foreach ($rel in 'trash\note.txt', 'trash\sub\inner.png', 'trash\sub\inner.jpg') { $fate[$rel] = 'deleted-with-directory' }
    foreach ($rel in 'bin\recycled.txt', 'bin\recycled.png') {
        try { Remove-ToRecycleBin "$root$rel"; $fate[$rel] = 'recycle-bin' } catch { Remove-Item "$root$rel" -Force; $fate[$rel] = 'deleted' }
    }
    Remove-Item "${root}gone\over.bin" -Force; $fate['gone\over.bin'] = 'deleted-then-overwritten'
    Sync-Volume $l
    # Reuse the space freed by over.bin where possible: fill the volume up to a remainder.
    [long]$freeBytes = (Get-PSDrive $l).Free
    [long]$fill = [Math]::Max([long]0, [long]($freeBytes - 96MB))
    if ($v.Fs -eq 'ntfs') { $fill = [Math]::Max([long]0, [long]($freeBytes - 1200MB)) }   # leave room for shadow copies
    $n = 0
    while ($fill -gt 0) {
        $chunk = [int][Math]::Min($fill, [long]64MB)
        New-Bin "${root}keep\filler_$n.bin" $chunk ($seed++)
        $fill -= $chunk; $n++
    }
    Sync-Volume $l
    if ($v.Fs -eq 'ntfs') { $s = New-Shadow $l; if ($s) { $shadows += $s } }
    Remove-Item "${root}gone\late.txt" -Force; $fate['gone\late.txt'] = 'deleted-after-second-shadow'
    Set-Content "${root}keep\after.txt" 'nach allen Loeschungen angelegt'
    Sync-Volume $l

    $list = foreach ($rel in ($state.Keys | Sort-Object)) {
        [ordered]@{
            path   = $rel.Replace('\', '/')
            size   = $state[$rel].size
            sha256 = $state[$rel].sha256
            fate   = $(if ($fate.ContainsKey($rel)) { $fate[$rel] } else { 'present' })
        }
    }
    $expected.volumes += [ordered]@{
        fs = $v.Fs; letter = "$l"; shadows = $shadows.Count; files = @($list)
        hint = 'present = allocated; deleted* = expected under [deleted]/...; recycle-bin = $Recycle.Bin ($I/$R); deleted-then-overwritten = name yes, content rather not'
    }
}

Write-Host 'Detaching VHD ...'
Invoke-Diskpart @("select vdisk file=`"$vhd`"", 'detach vdisk') | Out-Null
$expected | ConvertTo-Json -Depth 6 | Set-Content -Path (Join-Path $Out 'expected.json') -Encoding UTF8
Write-Host "Done: $vhd"
Write-Host "Expected: $(Join-Path $Out 'expected.json')"
