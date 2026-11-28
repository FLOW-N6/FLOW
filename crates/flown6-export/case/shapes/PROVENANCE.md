# Vendored CASE/UCO ontologies (SHACL shapes)

The Turtle files under this directory are unmodified copies of the ontology files of the pinned
CASE version. UCO and CASE keep OWL definitions and SHACL shapes in the same files; exactly these
shapes are checked by `tools/case-validate.sh` (pyshacl via `case_validate`), and from them
`tools/case/shapes_light.py` generates the file `../shapes-light.json` for the built-in structural
check (`flown6_export::validate_case_light`).

| Directory | Project | Repository | Tag | Commit | License |
| --- | --- | --- | --- | --- | --- |
| `uco-1.5.0/` | Unified Cyber Ontology (UCO) | https://github.com/ucoProject/UCO (`ontology/`) | `1.5.0` | `7ebb3957e9e9a2e1bb9c66cd1ede8c912a726344` | Apache-2.0 (`uco-1.5.0/LICENSE`) |
| `case-1.5.0/` | Cyber-investigation Analysis Standard Expression (CASE) | https://github.com/casework/CASE (`ontology/`) | `1.5.0` | `8073d5a0a4f8741799adfe0c494d58fd6472acaa` | Apache-2.0 (`case-1.5.0/LICENSE`) |

Retrieved on 2026-10-28. The directory structure below `ontology/` is kept; there is no NOTICE file
in the source repositories. Updating: check out the new tags, replace the files, raise
`case_version`/`uco_version` in `../mapping.json`, run `tools/case/shapes_light.py`, and update
the version in `tools/case-validate.sh` and `docs/decisions/0005-case-export.md`.
