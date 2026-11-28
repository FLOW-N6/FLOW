# Generates synthetic ESE databases (ADR 0038) with Windows' own ESE engine (esent.dll):
#   WebCacheV01.dat  – layout like the Internet/Edge cache (32 KiB pages): Containers, Container_1
#                      (history, MSHist), Container_2 (content), Container_3 (iedownload)
#   SRUDB.dat        – layout like SRUM (4 KiB pages): SruDbIdMapTable, network and app usage
# All values are made up (user quorvin, example.org/.net, recognisably synthetic SID).
# Usage (Windows PowerShell 5.1):  powershell -ExecutionPolicy Bypass -File make_ese_fixtures.ps1 <target-folder>
param([Parameter(Mandatory = $true)][string]$Out)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class Esent {
    [StructLayout(LayoutKind.Sequential)]
    public struct COLDEF {
        public uint cbStruct; public uint columnid; public uint coltyp;
        public ushort wCountry; public ushort langid; public ushort cp; public ushort wCollate;
        public uint cbMax; public uint grbit;
    }
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetSetSystemParameterW(ref IntPtr inst, IntPtr ses, uint id, IntPtr l, string s);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetCreateInstanceW(out IntPtr inst, string name);
    [DllImport("esent.dll")] static extern int JetInit(ref IntPtr inst);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetBeginSessionW(IntPtr inst, out IntPtr ses, string u, string p);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetCreateDatabaseW(IntPtr ses, string file, string connect, out uint db, uint grbit);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetCreateTableW(IntPtr ses, uint db, string name, int pages, int density, out IntPtr tab);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetAddColumnW(IntPtr ses, IntPtr tab, string name, ref COLDEF def, byte[] dflt, uint cb, out uint col);
    [DllImport("esent.dll")] static extern int JetBeginTransaction(IntPtr ses);
    [DllImport("esent.dll")] static extern int JetCommitTransaction(IntPtr ses, uint grbit);
    [DllImport("esent.dll")] static extern int JetPrepareUpdate(IntPtr ses, IntPtr tab, uint prep);
    [DllImport("esent.dll")] static extern int JetSetColumn(IntPtr ses, IntPtr tab, uint col, byte[] data, uint cb, uint grbit, IntPtr info);
    [DllImport("esent.dll")] static extern int JetUpdate(IntPtr ses, IntPtr tab, IntPtr bm, uint cb, IntPtr actual);
    [DllImport("esent.dll")] static extern int JetCloseTable(IntPtr ses, IntPtr tab);
    [DllImport("esent.dll")] static extern int JetCloseDatabase(IntPtr ses, uint db, uint grbit);
    [DllImport("esent.dll")] static extern int JetResizeDatabase(IntPtr ses, uint db, uint cpg, out uint actual, uint grbit);
    [DllImport("esent.dll", CharSet = CharSet.Unicode)] static extern int JetDetachDatabaseW(IntPtr ses, string file);
    [DllImport("esent.dll")] static extern int JetEndSession(IntPtr ses, uint grbit);
    [DllImport("esent.dll")] static extern int JetTerm(IntPtr inst);

    static void Ok(int r, string what) { if (r < 0) throw new Exception(what + ": JET error " + r); }

    public static IntPtr Inst; public static IntPtr Ses; public static uint Db;

    public static void Open(string dir, string file, int pageSize) {
        IntPtr g = IntPtr.Zero;
        Ok(JetSetSystemParameterW(ref g, IntPtr.Zero, 64, (IntPtr)pageSize, null), "page size");
        Ok(JetCreateInstanceW(out Inst, "flowfixture" + pageSize), "instance");
        Ok(JetSetSystemParameterW(ref Inst, IntPtr.Zero, 0, IntPtr.Zero, dir), "system path");
        Ok(JetSetSystemParameterW(ref Inst, IntPtr.Zero, 1, IntPtr.Zero, dir), "temp path");
        Ok(JetSetSystemParameterW(ref Inst, IntPtr.Zero, 2, IntPtr.Zero, dir), "log path");
        Ok(JetSetSystemParameterW(ref Inst, IntPtr.Zero, 34, IntPtr.Zero, "Off"), "recovery off");
        // JET_paramDbExtensionSize: grow in small steps (small fixtures).
        Ok(JetSetSystemParameterW(ref Inst, IntPtr.Zero, 18, (IntPtr)16, null), "extension size");
        Ok(JetInit(ref Inst), "init");
        Ok(JetBeginSessionW(Inst, out Ses, "", ""), "session");
        Ok(JetCreateDatabaseW(Ses, file, null, out Db, 0x200), "create db");
    }

    public static IntPtr Table(string name) {
        IntPtr t; Ok(JetBeginTransaction(Ses), "begin");
        Ok(JetCreateTableW(Ses, Db, name, 1, 100, out t), "table " + name);
        Ok(JetCommitTransaction(Ses, 0), "commit"); return t;
    }

    // type: 15 LongLong, 14 UnsignedLong, 4 Long, 2 UnsignedByte, 8 DateTime, 10 Text, 12 LongText, 11 LongBinary
    public static uint Col(IntPtr t, string name, uint typ, bool tagged) {
        COLDEF d = new COLDEF();
        d.cbStruct = (uint)Marshal.SizeOf(typeof(COLDEF)); d.coltyp = typ;
        if (typ == 10 || typ == 12) d.cp = 1200;
        if (typ == 10) d.cbMax = 255;
        d.grbit = tagged ? 0x2u : ((typ == 10 || typ == 11 || typ == 12) ? 0u : 0x1u);
        uint c; Ok(JetBeginTransaction(Ses), "begin");
        Ok(JetAddColumnW(Ses, t, name, ref d, null, 0, out c), "column " + name);
        Ok(JetCommitTransaction(Ses, 0), "commit"); return c;
    }

    // One row: pairs (column ID, bytes).
    public static void Insert(IntPtr t, uint[] cols, byte[][] vals) {
        Ok(JetBeginTransaction(Ses), "begin");
        Ok(JetPrepareUpdate(Ses, t, 0), "prepare");
        for (int i = 0; i < cols.Length; i++) {
            if (vals[i] == null || vals[i].Length == 0) continue;
            Ok(JetSetColumn(Ses, t, cols[i], vals[i], (uint)vals[i].Length, 0, IntPtr.Zero), "set");
        }
        Ok(JetUpdate(Ses, t, IntPtr.Zero, 0, IntPtr.Zero), "update (columns " + string.Join(",", Array.ConvertAll(cols, x => x.ToString())) + ")");
        Ok(JetCommitTransaction(Ses, 0), "commit");
    }

    public static void Close(IntPtr[] tables, string file) {
        foreach (IntPtr t in tables) Ok(JetCloseTable(Ses, t), "close table");
        // Shrink the file to the used pages (JET_bitResizeDatabaseOnlyShrink) so that the
        // fixtures stay small; older Windows versions leave it unchanged.
        uint actual; JetResizeDatabase(Ses, Db, 1, out actual, 0x2);
        Ok(JetCloseDatabase(Ses, Db, 0), "close db");
        Ok(JetDetachDatabaseW(Ses, file), "detach");
        Ok(JetEndSession(Ses, 0), "end session");
        Ok(JetTerm(Inst), "term");
    }

    public static byte[] I64(long v) { return BitConverter.GetBytes(v); }
    public static byte[] U32(uint v) { return BitConverter.GetBytes(v); }
    public static byte[] I32(int v) { return BitConverter.GetBytes(v); }
    public static byte[] Txt(string s) { return Encoding.Unicode.GetBytes(s); }
    public static byte[] Ole(DateTime utc) { return BitConverter.GetBytes(utc.ToOADate()); }
    public static long Ft(DateTime utc) { return utc.ToFileTimeUtc(); }
}
'@

function Utc([string]$s) { [DateTime]::SpecifyKind([DateTime]::Parse($s, [Globalization.CultureInfo]::InvariantCulture), 'Utc') }

$work = Join-Path $env:TEMP ("flow-ese-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
$sep = [IO.Path]::DirectorySeparatorChar

# ---------------------------------------------------------------- WebCacheV01.dat (32 KiB)
$wc = Join-Path $work 'WebCacheV01.dat'
[Esent]::Open("$work$sep", $wc, 32768)
$ct = [Esent]::Table('Containers')
$c = @{}
$c.ContainerId = [Esent]::Col($ct, 'ContainerId', 15, $false)
$c.SetId = [Esent]::Col($ct, 'SetId', 14, $false)
$c.Flags = [Esent]::Col($ct, 'Flags', 14, $false)
$c.Name = [Esent]::Col($ct, 'Name', 10, $false)
$c.Directory = [Esent]::Col($ct, 'Directory', 12, $true)
$containers = @(
    @(1, 'MSHist012026101920261020', 'C:\Users\quorvin\AppData\Local\Microsoft\Windows\History\History.IE5\MSHist012026101920261020\'),
    @(2, 'Content', 'C:\Users\quorvin\AppData\Local\Microsoft\Windows\INetCache\IE\'),
    @(3, 'iedownload', 'C:\Users\quorvin\AppData\Local\Microsoft\Windows\IEDownloadHistory\')
)
foreach ($x in $containers) {
    [Esent]::Insert($ct, @($c.ContainerId, $c.SetId, $c.Flags, $c.Name, $c.Directory),
        @([Esent]::I64($x[0]), [Esent]::U32(0), [Esent]::U32(64), [Esent]::Txt($x[1]), [Esent]::Txt($x[2])))
}
$tables = @($ct)
# Common schema of the Container_N tables (excerpt).
function New-Container([int]$id) {
    $t = [Esent]::Table("Container_$id")
    $k = @{}
    $k.EntryId = [Esent]::Col($t, 'EntryId', 15, $false)
    $k.ContainerId = [Esent]::Col($t, 'ContainerId', 15, $false)
    $k.AccessCount = [Esent]::Col($t, 'AccessCount', 14, $false)
    $k.ModifiedTime = [Esent]::Col($t, 'ModifiedTime', 15, $false)
    $k.ExpiryTime = [Esent]::Col($t, 'ExpiryTime', 15, $false)
    $k.AccessedTime = [Esent]::Col($t, 'AccessedTime', 15, $false)
    $k.Url = [Esent]::Col($t, 'Url', 12, $true)
    $k.Filename = [Esent]::Col($t, 'Filename', 12, $true)
    $k.ResponseHeaders = [Esent]::Col($t, 'ResponseHeaders', 11, $true)
    return ,@($t, $k)
}
function Add-Entry($tk, [int]$cid, [long]$eid, [int]$count, [string]$accessed, [string]$url, [string]$file, [byte[]]$headers) {
    $t = $tk[0]; $k = $tk[1]
    $a = Utc $accessed
    $cols = @($k.EntryId, $k.ContainerId, $k.AccessCount, $k.ModifiedTime, $k.ExpiryTime, $k.AccessedTime, $k.Url)
    $vals = @([Esent]::I64($eid), [Esent]::I64($cid), [Esent]::U32($count), [Esent]::I64([Esent]::Ft($a.AddMinutes(-2))),
        [Esent]::I64([Esent]::Ft($a.AddDays(20))), [Esent]::I64([Esent]::Ft($a)), [Esent]::Txt($url))
    if ($file) { $cols += $k.Filename; $vals += , [Esent]::Txt($file) }
    if ($headers) { $cols += $k.ResponseHeaders; $vals += , $headers }
    [Esent]::Insert($t, $cols, $vals)
}
$h = New-Container 1
Add-Entry $h 1 1 3 '2026-10-19T08:15:30' ':2026101920261020: quorvin@https://www.example.org/tide-tables' $null
Add-Entry $h 1 2 1 '2026-10-19T08:21:05' ':2026101920261020: quorvin@https://lantern.example.net/festival/programme?day=2' $null
Add-Entry $h 1 3 1 '2026-10-19T09:02:44' ':2026101920261020: quorvin@file:///C:/Users/quorvin/Documents/harbour-walk.txt' $null
# Long value (> 1 KiB): stored in the table's long-value tree.
$long = 'https://www.example.org/search?q=' + ('paper+boats+' * 120)
Add-Entry $h 1 4 2 '2026-10-19T09:10:00' (":2026101920261020: quorvin@" + $long) $null
$ctab = New-Container 2
Add-Entry $ctab 2 1 1 '2026-10-19T08:15:31' 'https://www.example.org/static/logo.png' 'logo[1].png'
$d = New-Container 3
# Download entry: binary header, then UTF-16 strings (referrer, MIME type, cache path, URL, target).
$dl = New-Object System.Collections.Generic.List[byte]
$dl.AddRange([byte[]](0x8c, 0, 0x0b, 0, 0, 0, 0, 0, 0, 0, 0x2c, 0x29, 0xd1, 0x53, 0x29, 0xfa, 0xea, 0x11, 0, 0, 0x93, 1, 0, 0))
foreach ($str in @('https://lantern.example.net/files/', 'application/pdf',
        'C:\Users\quorvin\AppData\Local\Microsoft\Windows\INetCache\IE\AB12CD34\programme[1].pdf',
        'https://lantern.example.net/files/programme.pdf', 'C:\Users\quorvin\Downloads\programme.pdf')) {
    $dl.AddRange([Esent]::Txt($str)); $dl.AddRange([byte[]](0, 0))
}
Add-Entry $d 3 1 1 '2026-10-19T08:30:12' 'iedownload:{6F1B2C3D-4E5F-4A6B-8C7D-9E0F1A2B3C4D}' $null $dl.ToArray()
$tables += @($h[0], $ctab[0], $d[0])
[Esent]::Close($tables, $wc)

# ---------------------------------------------------------------- SRUDB.dat (4 KiB)
$sr = Join-Path $work 'SRUDB.dat'
[Esent]::Open("$work$sep", $sr, 4096)
$idt = [Esent]::Table('SruDbIdMapTable')
$i = @{}
$i.IdType = [Esent]::Col($idt, 'IdType', 2, $false)
$i.IdIndex = [Esent]::Col($idt, 'IdIndex', 4, $false)
$i.IdBlob = [Esent]::Col($idt, 'IdBlob', 11, $true)
$ids = @(
    @(0, 1, [Esent]::Txt('\Device\HarddiskVolume3\Program Files\Lantern\lantern.exe')),
    @(0, 2, [Esent]::Txt('\Device\HarddiskVolume3\Windows\System32\svchost.exe')),
    @(3, 3, [byte[]](1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 0x01, 0xCA, 0x9A, 0x3B, 0x02, 0xCA, 0x9A, 0x3B, 0x03, 0xCA, 0x9A, 0x3B, 0xE9, 3, 0, 0))
)
foreach ($x in $ids) { [Esent]::Insert($idt, @($i.IdType, $i.IdIndex, $i.IdBlob), @([byte[]]@([byte]$x[0]), [Esent]::I32($x[1]), $x[2])) }

$nt = [Esent]::Table('{973F5D5C-1D90-4944-BE8E-24B94231A174}')
$n = @{}
$n.AutoIncId = [Esent]::Col($nt, 'AutoIncId', 4, $false)
$n.TimeStamp = [Esent]::Col($nt, 'TimeStamp', 8, $false)
$n.AppId = [Esent]::Col($nt, 'AppId', 4, $false)
$n.UserId = [Esent]::Col($nt, 'UserId', 4, $false)
$n.InterfaceLuid = [Esent]::Col($nt, 'InterfaceLuid', 15, $false)
$n.BytesSent = [Esent]::Col($nt, 'BytesSent', 15, $false)
$n.BytesRecvd = [Esent]::Col($nt, 'BytesRecvd', 15, $false)
$rows = @(@(1, '2026-10-19T09:00:00', 1, 3, 4096, 812345), @(2, '2026-10-19T10:00:00', 2, 3, 1200, 5400), @(3, '2026-10-19T10:00:00', 1, 3, 77, 9100))
foreach ($r in $rows) {
    [Esent]::Insert($nt, @($n.AutoIncId, $n.TimeStamp, $n.AppId, $n.UserId, $n.InterfaceLuid, $n.BytesSent, $n.BytesRecvd),
        @([Esent]::I32($r[0]), [Esent]::Ole((Utc $r[1])), [Esent]::I32($r[2]), [Esent]::I32($r[3]), [Esent]::I64(1689399632855040), [Esent]::I64($r[4]), [Esent]::I64($r[5])))
}
$at = [Esent]::Table('{D10CA2FE-6FCF-4F6D-848E-B2E99266FA89}')
$p = @{}
$p.AutoIncId = [Esent]::Col($at, 'AutoIncId', 4, $false)
$p.TimeStamp = [Esent]::Col($at, 'TimeStamp', 8, $false)
$p.AppId = [Esent]::Col($at, 'AppId', 4, $false)
$p.UserId = [Esent]::Col($at, 'UserId', 4, $false)
$p.ForegroundCycleTime = [Esent]::Col($at, 'ForegroundCycleTime', 15, $false)
$p.BackgroundCycleTime = [Esent]::Col($at, 'BackgroundCycleTime', 15, $false)
$p.FaceTime = [Esent]::Col($at, 'FaceTime', 15, $false)
$p.ForegroundBytesRead = [Esent]::Col($at, 'ForegroundBytesRead', 15, $false)
$p.ForegroundBytesWritten = [Esent]::Col($at, 'ForegroundBytesWritten', 15, $false)
$rows = @(@(1, '2026-10-19T09:00:00', 1, 3, 9876543210, 1234567, 3060000000, 28672, 8192), @(2, '2026-10-19T10:00:00', 2, 3, 0, 55500000, 0, 4096, 0))
foreach ($r in $rows) {
    [Esent]::Insert($at, @($p.AutoIncId, $p.TimeStamp, $p.AppId, $p.UserId, $p.ForegroundCycleTime, $p.BackgroundCycleTime, $p.FaceTime, $p.ForegroundBytesRead, $p.ForegroundBytesWritten),
        @([Esent]::I32($r[0]), [Esent]::Ole((Utc $r[1])), [Esent]::I32($r[2]), [Esent]::I32($r[3]), [Esent]::I64($r[4]), [Esent]::I64($r[5]), [Esent]::I64($r[6]), [Esent]::I64($r[7]), [Esent]::I64($r[8])))
}
[Esent]::Close(@($idt, $nt, $at), $sr)

New-Item -ItemType Directory -Force -Path $Out | Out-Null
Copy-Item $wc, $sr -Destination $Out
Remove-Item -Recurse -Force $work
Write-Output "written: $Out\WebCacheV01.dat, $Out\SRUDB.dat"
