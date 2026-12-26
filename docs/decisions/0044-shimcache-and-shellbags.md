# 0044 – ShimCache (AppCompatCache) and ShellBags

Date: 2026-11-12 · Status: accepted · extends: 0039 (Windows traces)

## Context

In Windows cases about access to confidential files and the execution of tools (e.g. a
timestomping tool), the decisive traces are often outside what FLOW read. FLOW read shortcuts,
jump lists, UserAssist, prefetch, Amcache and the USN journal, but two central Windows artifacts
were missing:

- **ShimCache / AppCompatCache** (SYSTEM hive): the evidence of execution or presence for programs,
  including deleted files and files started from network drives (`\\<host>\<share>\tools\`).
- **ShellBags** (UsrClass.dat/NTUSER): the evidence of which folders a user opened in Explorer – also
  on network shares (`Network\<host>\<share>\…`) – a second, independent evidence of network access.

Both are standard Windows forensics and occur on practically every Windows system.

## Decision

Two new source kinds with their own readers in `flown6-engine` (own implementation based on public
format descriptions); both use the existing regf parser (`registry::Hive`) and replay the `.LOG`
files for a hive that was not written cleanly (`with_logs`, ADR 0039).

### `kind: shimcache` (`shimcache.rs`)

Reads every ControlSet in the SYSTEM hive and the value `…\Control\Session Manager\AppCompatCache\
AppCompatCache`. Formats: Windows 10/11 (`10ts` entries), Windows 8/8.1 (`00ts`/`10ts`) and
Windows 7 (header magic `0xBADC0FEE`, 32/64-bit). One row per program: `path`, `last_modified`
(FILETIME of the file at cache time), `position` (0 = newest), `executed` (Win7/8 only),
`source_key`. Description `windows/Microsoft.Windows.Shimcache/appcompatcache`.

### `kind: shellbags` (`shellbags.rs`)

Opens UsrClass.dat (or NTUSER), collects the `BagMRU` tree and reconstructs the full folder path per
node from the chain of shell items. The name decoder covers drives (0x2F), directories/files
(0x30–0x3F; Unicode long name robustly as the longest Latin UTF-16 run, both byte alignments checked,
otherwise ASCII short name), network locations (0x40–0x4F) and root folders with GUID (0x1F). One row
per folder: `path`, `name`, `last_written` (FILETIME of the node, ≈ last access), `slot`,
`source_key`. Description `windows/Microsoft.Windows.Shellbags/shellbags`.

### Fixtures

Synthetic, with own writers (`tools/fixtures/make_{shimcache,shellbags}_fixtures.py`, the regf
writer comes from `make_registry_fixtures.py`): a SYSTEM hive with AppCompatCache (10ts) and a
UsrClass.dat with a BagMRU tree of drive, directory and network shell items. Values invented
(quorvin, documentation addresses).

### Addendum, December 2026: Windows 8 layout, unreadable entries

- ShimCache: the entries of Windows 8/8.1 are read with their own layout if it validates over the whole
  value, otherwise as before. An unknown header or a value damaged after some entries is a file error
  with what was read, no longer an empty or silently shortened result.
- ShellBags: the long name is read from its extension block; only without a usable block does the
  longest-run method apply. Folders with levels of an unknown kind and folders without any readable
  name are counted in a file error.

## Consequences

- Windows images now yield evidence of execution/presence (ShimCache) and folder access (ShellBags)
  as artifact kinds of their own – both also name deleted objects and network/removable-media paths
  that other traces do not show.
- Compatible with the canonical data layer: categories `activity` (ShimCache) and `documents`
  (ShellBags).

## Checked

- Unit tests (10ts entries; shell item names drive/directory). Both descriptions pass
  `flowN6 validate`; whole catalog 466 green; Clippy for `flown6-engine` clean.
- Against real SYSTEM hives: ShimCache entries incl. programs started from network shares and
  locally. Against real UsrClass.dat files: ShellBags name network share folders and local user
  folders.
- Not covered (deliberately): ShimCache Windows XP (0xDEADBEEF), the "executed" flags under
  Windows 10 (not reliable there), rare shell item types (property store) and the view data of the
  bags (`Bags\N\Shell`); RecentDocs/OpenSaveMRU/LastVisitedMRU (partly covered via LNK/jump lists).
