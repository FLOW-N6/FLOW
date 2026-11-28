# ADR 0003 – Sources for the catalog seed

- **Date:** 2026-10-28
- **Status:** accepted

## Context

Section 11 requires the catalog to be populated from publicly documented sources whose license
unambiguously permits use. For each source the license file is read first and recorded here (project,
license, commit, date, decision). Anything not 100 % clearly permitted is not used.

## Decision

Used are iLEAPP and ALEAPP (MIT), Plaso and dfDateTime (Apache-2.0, format and time knowledge
only), ForensicArtifacts (Apache-2.0, paths) and exactly one file of the Kaitai format gallery
(`log/glibc_utmp.ksy`, CC0-1.0 according to its own header). Individual scripts with their own or a
third-party copyright header were left out. The entries per platform follow below; full license texts
are in `licenses/third-party/` and in `THIRD_PARTY_LICENSES`.

## Consequences

All ported files carry `status: seed`, `seeded_at`, `derived_from` with commit and a
`truth.jsonl` that only checks field existence and types. `flowN6 validate` rejects files without a complete
`derived_from` or with a source outside `THIRD_PARTY_LICENSES`. The weekly
catalog run reports seeds without verification after 90 days as an issue "test device wanted".


## Catalog seed sources for Android

Date: 2026-10-28.

Each source was cloned read-only (`git clone --depth 1`); its LICENSE file was read before any other
file of the repository was opened. Full license texts are in `licenses/third-party/<Project>.txt`.
Covers Android system artifacts and Android apps, including Chrome, Firefox and Samsung Internet on Android.

| Project | URL | License | Commit | Date checked | Decision |
| --- | --- | --- | --- | --- | --- |
| ALEAPP | https://github.com/abrignoni/ALEAPP | MIT (`LICENSE`, Copyright (c) 2020 Alexis Brignoni) | 1822b5733f528d0ecac15bb86a73ecd54a1e193e | 2026-10-28 | **Used** for paths, queries, column mapping and time formats, only from `scripts/artifacts/*.py` files without a license header of their own. Skipped (own or third-party license/copyright header, not 100 % clear for us): `FCMQueuedMessage*.py` / `FCMQueuedMessages*.py` (third-party copyright header), `djiFlightRecordTxt.py` (third-party copyright notices). Not used: vendored code listed in `ATTRIBUTIONS.md` (`scripts/realm_parser.py`, Apache-2.0 from crush-forensics; not needed). |
| ForensicArtifacts/artifacts | https://github.com/ForensicArtifacts/artifacts | Apache-2.0 (`LICENSE`, no NOTICE file) | f5344bbf8275d3b3480b97a68aa12613c35ce906 | 2026-10-28 | Allowed, but **not used for Android**: the repository contains no Android artifact definitions. |
| Plaso | https://github.com/log2timeline/plaso | Apache-2.0 (`LICENSE`, no NOTICE file) | ee5a0ab4f7af07f61b0554ba8edc0700514efc5a | 2026-10-28 | **Used** for format knowledge only: `plaso/parsers/sqlite_plugins/android_*.py`, `chrome_*.py`, `firefox_*.py` (table/column names and time formats, cross-checked against ALEAPP). |

Result: 133 seed descriptions under `catalog/descriptions/android/` (53 packages), all `status: seed`,
fixtures from `tools/seedgen/android/*.py` (run via `run_all.py`, deterministic), checked with
`tools/seedgen/check_queries.py` (removed 2026-11-21; `flowN6 validate` checks the same and more). Every ALEAPP script used was read and each description written by hand;
deviations from the source (corrected joins, quoting, unit handling) are noted in the YAML comments.

Not ported for technical, not license, reasons: Signal and Threema message stores (SQLCipher, key needed),
protobuf/binary/ABX stores (notification history, usagestats, recent tasks, Gmail bodies, Maps .cs files,
build.prop / bt_config.conf text formats, ABX-encoded system XML of Android 12+).

Not used: every deny-list source of implementation guide section 11. No source with an unclear license
was opened beyond its license file.

## Catalog seed sources for iOS and desktop (browsers, filesystem, OS logs)

Date: 2026-10-28.

Each source was cloned read-only (`git clone --depth 1`); its LICENSE file was read before any other
file of the repository was opened. Full license texts are in `licenses/third-party/<Project>.txt`.

| Project | URL | License | Commit | Date checked | Decision |
| --- | --- | --- | --- | --- | --- |
| iLEAPP | https://github.com/abrignoni/iLEAPP | MIT (`LICENSE`, Copyright (c) 2020 Alexis Brignoni) | 41ecc6b8cbcb2a67aaba3f8deaf9c0206b01f2db | 2026-10-28 | **Used** for paths, queries, column mapping, time formats. Only `scripts/artifacts/*.py` was used. Not used: `scripts/parse3.py` (GPL header, deny), vendored third-party code listed in `ATTRIBUTIONS.md` (not needed). |
| ForensicArtifacts/artifacts | https://github.com/ForensicArtifacts/artifacts | Apache-2.0 (`LICENSE`, no NOTICE file) | f5344bbf8275d3b3480b97a68aa12613c35ce906 | 2026-10-28 | **Used** for paths (desktop browsers, Linux login records, macOS/iOS locations). |
| Plaso | https://github.com/log2timeline/plaso | Apache-2.0 (`LICENSE`, no NOTICE file) | ee5a0ab4f7af07f61b0554ba8edc0700514efc5a | 2026-10-28 | **Used** for format knowledge: Chrome/Firefox/Safari SQLite parsers, utmp parser, time formats. |
| dfDateTime | https://github.com/log2timeline/dfdatetime | Apache-2.0 (`LICENSE`, no NOTICE file) | 246670ceccc636dc2e101797e6df6d7c51099522 | 2026-10-28 | **Used** for epoch/unit facts of WebKit, Cocoa, POSIX timestamps. |
| Kaitai Struct format gallery | https://github.com/kaitai-io/kaitai_struct_formats | per file (`meta.license`); repository has no global LICENSE | f38fd7de89aa6cc171624ba08a0647e06e2ade47 | 2026-10-28 | **Used only** `log/glibc_utmp.ksy` (`meta.license: CC0-1.0`), header kept, adapted to `catalog/formats/linux/glibc_utmp.ksy`. No other gallery file used. |

Not used: RLEAPP and VLEAPP (not needed for the selected artifacts), every deny-list source of
implementation guide section 11. No source with an unclear license was opened beyond its license file.

### Use per area (state 2026-10-28)

- iOS (93 descriptions): iLEAPP for every iOS file (`query and column mapping`); Plaso additionally cited
  (`format knowledge only`) for Notes (`ios_notes.py`), Accounts (`ios_accounts.py`), DataUsage (`ios_datausage.py`),
  netusage (`ios_netusage.py`); dfDateTime/Plaso for `ios/filesystem/timestamps`.
- Desktop (81 descriptions on windows/macos/linux): ForensicArtifacts (`paths only`) for browser profile paths,
  Plaso (`format knowledge only`) for Chrome/Firefox/Safari/quarantine/TCC/KnowledgeC/Windows Timeline/utmp,
  dfDateTime for epochs, Kaitai gallery for `catalog/formats/linux/glibc_utmp.ksy` (CC0-1.0).
- Own work: `catalog/formats/macos/utmpx.ksy`, written from Plaso's `utmp.yaml`/`utmpx.py` format facts,
  `meta.license: AGPL-3.0-or-later`.

### Skipped (not a license question unless noted)

Nothing was skipped for license reasons beyond `iLEAPP/scripts/parse3.py` (GPL header), which was not needed.
Not expressible in schema v1: Signal (SQLCipher), Instagram/Telegram message bodies (keyed-archive / Postbox
binary), WeChat messages (per-chat table names), notes bodies (gzip+protobuf), unified logs (tracev3), EVTX,
registry, Safari `Cookies.binarycookies`, text logs (syslog, dpkg/apt). TikTok: time unit not established by the
source. Zoom: path/IDs collide with the PII gate's e-mail heuristic.

## Addendum 2026-11-10: sources outside the catalog

Anything that is not in description files but is used as format knowledge or as a shipped file
is likewise listed with its license in `licenses/third-party/` and thus in `THIRD_PARTY_LICENSES`:

| Source | URL | License | Version | Use |
| --- | --- | --- | --- | --- |
| ccl-segb | https://github.com/cclgroupltd/ccl-segb | MIT | `23c3f7d3d969a79627b738ba0a2486c31d675753` | format knowledge SEGB v1/v2 (ADR 0010), no code |
| segb-core | https://crates.io/crates/segb-core/0.2.0 | Apache-2.0 | 0.2.0 | format knowledge SEGB (offsets), no code, no dependency |
| libyal format descriptions (libewf, libbde, libfsntfs, libfsapfs, libfshfs) | https://github.com/libyal | GFDL-1.3-or-later | commits in `licenses/third-party/libyal-format-descriptions.txt` | format knowledge EWF, BitLocker, NTFS, decmpfs; no text, no code |
| mdplistlib | https://github.com/snoop168/mdplistlib | MIT | `a2a7a73e5a987bab1eee7fd2c87454e968aacaa9` | format knowledge MDPlist (ADR 0017), `derived_from` in 2 descriptions |
| PDQ (ThreatExchange) | https://github.com/facebook/ThreatExchange | BSD license (text in `licenses/third-party/PDQ.txt`) | – | port `crates/flown6-case/src/pdq.rs` (ADR 0019) |
| Inter (font) | https://github.com/rsms/inter | OFL-1.1 | v4.1 (`e3a3d4c57d5ecc01453a575621882a384c1995a3`), file version 4.001 | shipped in `web/public/fonts/` |

Further format descriptions (Linux kernel documentation, xfs-documentation, erofs-utils, jfsutils,
BSD UFS, YAFFS, LVM2 and mdadm headers or documentation, ECMA/OSTA/manufacturer specifications)
are named in the header of the respective module under `crates/flown6-image/src/`; neither code
nor text was taken from them.

Output, documentation and blog articles of commercial forensic tools are not used as a source
and not named (deny list, section 11).
