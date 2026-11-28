# 0051 – Windows 11 PCA, UTF-16 text logs, decoded PowerShell commands

Date: 2026-11-12 · Status: accepted · extends: 0039 (event logs), 0048, 0050

## Context

Further gaps on Windows systems:

- **PCA** (Windows 11): `C:\Windows\appcompat\pca` holds
  the logs of the *Program Compatibility Assistant* (from Windows 11 22H2). They name launched
  programs with time, including ones missing from Prefetch. FLOW did not read them.
- `PcaGeneralDb0.txt` is **UTF-16LE without BOM**; the source kind `text` only read UTF-8 and would have
  treated the file as garbage. Many Windows text logs are UTF-16.
- **Encoded PowerShell** (see also ADR 0039): attackers often start
  PowerShell with `-EncodedCommand` (Base64 over UTF-16LE). FLOW showed the events, but only the
  Base64 text – AMSI bypass, reverse shell and download address stayed invisible.

## Decision

- **Source kind `text` recognises UTF-16**: BOM `FF FE`/`FE FF` → UTF-16LE/BE, BOM `EF BB BF` → UTF-8 without
  BOM; without BOM UTF-16LE if in the first bytes almost every odd byte is 0 and the even ones are not.
- **PCA**: `windows/Microsoft.Windows.PCA/app_launch` (`PcaAppLaunchDic.txt`: program and last
  launch, UTC) and `windows/Microsoft.Windows.PCA/general_db` (`PcaGeneralDb0/1.txt`: time, status,
  program, description, vendor, version, program ID, exit/resolution hint), both `kind: text`.
- **Decode steps** `base64` (text → bytes; standard or URL alphabet, with/without padding,
  whitespace allowed) and `utf16le` (bytes → text).
- `windows/Microsoft.Windows.EventLog/encoded_powershell`: searches the event data of
  process starts (4688, Sysmon 1), service installations (7045), PowerShell engine/pipeline (400, 403,
  600, 800, 4103) and script blocks (4104) of all logs for `-e`/`-enc`/`-ec`/`-EncodedCommand`
  with a Base64 argument and decodes it (`records` over `data.*`, `pattern`, `decode: [base64, utf16le]`).
  One row per finding with plain text, encoded argument and event.

## Consequences

- Program launches under Windows 11 additionally appear from PCA; UTF-16 logs can be described
  with `kind: text`.
- Encoded PowerShell commands are shown in plain text in a collection of their own (category "System logs");
  the same commands often appear several times (400/600/800 per launch).

## Checked

- Unit tests: UTF-16LE with/without BOM, UTF-8 BOM; descriptions pass `flowN6 validate` (PCA fixtures
  in ASCII and UTF-16LE; synthetic 4688 with `-enc`).
- Real data: PCA files of Windows 11 images; encoded PowerShell commands in event logs are
  decoded and readable.
