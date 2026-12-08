# ADR 0093: Packed catalog (`catalog.zip`)

Status: accepted, implemented (2026-12-08) · relates to: 0006 (desktop app, portable ZIP), 0060
(local catalog), 0065 (hardening against broken data), 0078 (catalog level)

## Context

The portable package shipped the catalog as a folder `catalog/` with everything in it except the
verification packages. The fixtures mirror device paths
(`fixtures/<package>/<version>/private/var/mobile/Containers/Data/Application/<uuid>/…`): up to
255 characters below `catalog/`, 78 files over 180. Unpacked into an ordinary folder on Windows
this exceeds the 260 character limit; Explorer skips or refuses such files. The paths cannot
simply be shortened: a fixture is a small image, and the description files are checked against
the real path of the device.

A run needs none of this: only the description files, the `.ksy` files they name and the schema
(longest path 88 characters). Fixtures and ground truth are for `flowN6 validate` and the
contribution flow, which work in a repository checkout.

## Decision

1. **A catalog is a folder or one file.** `Catalog::load` accepts a ZIP archive in place of the
   folder (`flown6_catalog::pack`). The archive is read into memory once per state of the file
   (size, modification time); **nothing is unpacked to disk**. Its files carry the virtual path
   `<archive>/<path in the catalog>`, so `Loaded::file`, `Loaded::root` and the callers that join
   a path below the catalog root stay as they are; `pack::read`, `read_to_string` and `is_file`
   serve a real file or one inside the archive (description files, `.ksy` in the engine and in
   the static checks, the content hash).
2. **Same catalog, same identity.** The content hash (`catalog_content_hash`) is computed from
   the description files and `.ksy` files as before; a packed catalog and its folder give the
   same hash and the same case (test `packed_official_catalog_equals_the_folder`).
3. **What the archive holds.** `descriptions/`, `formats/`, `schema/` and whatever else a
   catalog contains, except `fixtures/`, `truth/` and `verification/`, which are not read even if
   present. An archive of the folder itself (`catalog/descriptions/…`) counts like one of its
   content.
4. **Hardening.** Entry names with `..`, a root or a drive are refused (the whole archive); at
   most 100 000 entries, 16 MiB per file, 256 MiB in total, read with a limit instead of trusting
   the stated size. A broken archive is an error of loading the catalog, not a panic.
5. **Where it is found.** Next to the program a folder `catalog` first, then `catalog.zip`
   (`detect_catalog`); `--catalog` and `FLOWN6_CATALOG` take a folder or an archive.
6. **Packaging.** `tools/package_portable.py` (Windows ZIP, Linux tarball) ships `catalog.zip`
   instead of `catalog/`: built deterministically (sorted, fixed time), without fixtures, ground
   truth and verification packages. The macOS bundle keeps the folder (no path limit there).

## Consequences

- The portable package unpacks on Windows without long paths; the catalog part shrinks from
  about 2150 files to one of about 1.2 MB.
- `flowN6 validate` needs a catalog folder with fixtures (a checkout); it does not run against
  the shipped archive. A folder `catalog/` placed next to the programs takes precedence.
- Catalog findings (`findings/`, contribution tools) are still read from a folder only; the
  official catalog has none.
- The catalog version of a packed catalog is always the content hash (`content:<hash>`): an
  archive is not a git checkout.
