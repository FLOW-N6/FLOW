# 0063 – Volatile data and memory of the running system

Date: 2026-11-14 · Status: accepted · extends: 0061 (live system and logical acquisition), 0021
(creating disk images), 0014 (status files of runs)

## Context

ADR 0061 made the running system a source for disk and logical acquisitions; RAM and volatile data
(processes, network connections) remained open. This data is lost at power-off and changes
constantly. Per RFC 3227 it is acquired in order of volatility, **before** the disk image: first
memory, then connections, ARP and routes, processes, sessions, interfaces.

Constraints:

- FLOW ships no kernel driver of its own (signing, risk of crashing the exhibit).
- Every collection changes the system (own process, launched tools, written files); this must be
  in the report, and raw outputs must remain verifiable.
- Tools on Windows output localized headings and states (`ABHÖREN`, `Auf Verbindung`) and write
  in the OEM code page.

## Decision

### Volatile data: `flown6_acquire::volatile::collect_volatile`

A **new** folder (if it exists, abort), containing one JSON file per section with the envelope
`{"section", "collected", "collectedUnixMs", "host", "source", "count", "records"}` (time in UTC
with milliseconds). Order and files:

| Section | File | Linux | Windows | macOS |
|---|---|---|---|---|
| System time, system | `system.json` | `/proc/sys/kernel`, `/proc/stat` (`btime`), `/proc/uptime`, `/etc/os-release`, `localtime_r` | PowerShell/CIM `Win32_OperatingSystem`, `TimeZoneInfo` | `sw_vers`, `uname -a`, `sysctl kern.boottime`, `localtime_r` |
| Connections | `connections.json` | `/proc/net/{tcp,tcp6,udp,udp6}`, process via socket inode in `/proc/<pid>/fd` | `netstat -ano` | `lsof -nP -i` (otherwise `netstat -anv`) |
| ARP | `arp.json` | `/proc/net/arp` | `arp -a` | `arp -an` |
| Routes | `routes.json` | `/proc/net/route`, `ipv6_route` | `route print` (IPv4 table) | `netstat -rn` |
| Processes | `processes.json` | `/proc/<pid>/{stat,status,cmdline,exe}`, `/etc/passwd` | CIM `Win32_Process` + `tasklist /v /fo csv` (user, session) | `ps -axww -o pid,ppid,user,lstart,comm` and `-o pid,args` |
| Open ports | `listening.json` | from connections + processes | likewise | likewise |
| Sessions | `sessions.json` | `utmp` | `query user` | `who` |
| Interfaces | `interfaces.json` | `getifaddrs` + `/sys/class/net` | CIM `Win32_NetworkAdapterConfiguration`, `ipconfig /all` | `getifaddrs`, `ifconfig -a` |

- System time first: it is the reference for all other points in time. `system.json` holds the
  system clock in UTC and local time, time zone and UTC offset; the comparison with a reference
  clock belongs in the investigator's log.
- Linux reads only `/proc`, `/sys` and `utmp` (no external programs); copies of the `/proc` files
  read are stored under `raw/`.
- Windows and macOS call built-in tools by **full path** (`%SystemRoot%\System32\…`,
  `/usr/sbin/…`; no search path that could have been redirected), on Windows without a window
  (`CREATE_NO_WINDOW`), with a 120 s time limit. The **unmodified** output (including stderr) is
  stored under `raw/`, each call with time and exit code in the report. Parsers work by column
  position (localized headings); Windows outputs are read as UTF-8, otherwise as code page 850;
  PowerShell writes UTF-8 and formats date values itself as ISO UTC.
- A failing section is listed in the report with its error; the others are collected anyway.
- `volatile.files.csv` (`path,bytes,sha256,written`) covers all files; the SHA-256 of the list is in
  the report `volatile.acquire.json`/`.txt` (with `LiveInfo`: computer, user, privileges, program path).
- Notes in the report: without administrator/root, details about other users' processes are
  missing; target on the system disk; WSL only collects the Linux environment.
- All parsers are platform-independent (`volatile::parse_*`) and tested on Linux.

### Memory: `flown6_acquire::volatile::acquire_memory`

- **Linux:** `/proc/kcore` is an ELF core; each `PT_LOAD` segment of the direct mapping carries its
  physical address in `p_paddr` (segments without one, `p_paddr` = −1, are vmalloc/modules). Only
  the top-level "System RAM" ranges from `/proc/iomem` are read, mapped to file offsets via
  `p_paddr` (method as in AVML; also `PN_XNUM`). Fallback `/dev/crash`, then `/dev/mem` (usually
  limited by `STRICT_DEVMEM`). Without root, `/proc/iomem` shows only zeros: clear error message
  before anything is written. Unreadable pages are filled with zeros and counted.
- **Formats:** LiME (default; per range a header with magic `0x4C694D45`, version 1, start, end
  inclusive, 8 reserved bytes, then the data; Volatility 3 reads it) or raw (offset = physical
  address, gaps filled with zeros). MD5/SHA-1/SHA-256 while writing; report
  `<target>.acquire.json`/`.txt` with source, ranges, hashes and `LiveInfo`. The target is never
  overwritten; on error or cancellation the partial file is removed.
- **Windows:** no driver of our own. If WinPmem (Apache-2.0, Velocidex) is present as `winpmem*.exe`
  next to `flowN6.exe`, in `tools\` next to it or at `FLOWN6_WINPMEM`, it writes a raw image
  (`go-winpmem*`: `acquire <target>`, otherwise `<target>`); FLOW checks administrator rights, shows
  progress from the file size, hashes afterwards and records the path and SHA-256 of WinPmem as well
  as its output (`<target>.winpmem.log`). If WinPmem is missing: error message saying where it belongs.
- **macOS:** not possible (SIP, Apple Silicon: no `/dev/mem`, no kernel extensions) – clear error
  message; volatile data still works.

### Interfaces

- CLI: `flowN6 live volatile -o <folder>`, `flowN6 live memory -o <target> [--format lime|raw]`
  (`docs/cli.md`), with `--json` and status file (`live-volatile`, `live-memory`).
- Server (`flown6-view::live_api`, feature `imager`): `POST /api/launcher/live/volatile {outDir}`,
  `POST /api/launcher/live/memory {target, format}`, `GET /api/launcher/live/{id}?since=N`,
  `POST /api/launcher/live/{id}/cancel`; background jobs as for image creation.

## Not implemented

- A kernel driver of our own (Windows) and RAM on macOS.
- Memory of individual processes, open files per process (`/proc/<pid>/fd` complete, handles on
  Windows), DNS cache (`ipconfig /displaydns`), scheduled tasks, clipboard.
- Network connections with process on Windows without administrator only via the PID (names from
  `processes.json`).
- UI in FLOW (the routes exist, the view is still missing).

## Check

- Rust tests (`cargo test -p flown6-acquire --lib volatile`): `/proc/net` addresses (IPv4, IPv6,
  v4-mapped), tables, `stat` with parentheses in the name, `utmp`, ARP/routes, time formats; Windows
  tools with German output (netstat, tasklist CSV, CIM JSON, arp, route print with "Auf
  Verbindung", query user, CP850); macOS tools (ps with spaces in the path, lsof, netstat, arp,
  netstat -rn, who, kern.boottime); synthetic ELF core with vmalloc and RAM segments →
  LiME and raw, gaps, unreadable pages, cancellation, `PN_XNUM`.
- `flowN6 live volatile` run on Linux (without root): all eight sections, hash list verified
  with `sha256sum -c`; `flowN6 live memory` without root aborts with a hint (exit 1); the
  server routes called in a test setup.
- **Not** checked: Windows and macOS at runtime (only cross-compiled with clippy), WinPmem,
  RAM acquisition on Linux with root (`/proc/kcore`), reading the LiME result with Volatility.

## Addendum 2026-11-27: English target names, cancel (IMG-17)

New acquisitions from the live panel write the volatile data to `<name>-volatile` (formerly
`-fluechtig`) and the memory to `<name>-ram.lime`. Nothing looks a folder up by its suffix, so
existing case folders keep their names and stay readable. The live panel has a **Cancel** button
for a running acquisition (`POST /api/launcher/live/{id}/cancel`); the job then ends as
`cancelled`.

## Addendum 2026-12-25: running acquisitions are listed

`GET /api/launcher/live` lists the live acquisitions of this program. The live panel uses it to
show a running acquisition again after a reload or a change of area, and FLOW's dashboard lists it
under FLOW Acquire with **Cancel**.
