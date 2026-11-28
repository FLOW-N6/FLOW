# Contributing to FLOW

Thank you! For now we accept two kinds of contributions:

1. **Description files** (the catalog) – as a pull request, see below.
2. **Issues**: bug reports and feature requests via the issue templates on GitHub.

For the time being we do not accept **engine code** (everything outside `catalog/`) as pull requests.
If you want to change something there, please open an issue describing the problem or request; the
maintainers take care of the implementation. This will change once the architecture and interfaces are stable.

## Description files – the easy way

You need a test device (no third-party data!), an hour of time and ground truth: a
screen recording, screenshots or a note of what you did on the device.

```sh
flowN6 contribute --image ./my-testimage --catalog ./catalog
```

The guided mode asks step by step and shows the diff at the end. Only after a literal
`yes` is a pull request created via your GitHub CLI. You do not need to know YAML, SQL or time formats.

Power users run the same flow with their own agent via `flowN6 mcp` and `agent/skill/`
(see `agent/README.md`), or write YAML by hand following `docs/description-format.md` and check with

```sh
flowN6 validate catalog/descriptions/<platform>/<package>/<artifact>.yaml
```

The complete flow for your own agent frameworks and manual work (rules, tools, templates,
compatibility with the canonical data layer, checklist) is described in
[`docs/catalog-authoring.md`](docs/catalog-authoring.md).

Rules for catalog PRs:

- **One PR per description file.** File name = last segment of the `id`.
- Increase `version` on every change of content; commit message `catalog(<package>): <artifact> v<n>`.
- Fixtures are **synthetic** (`flowN6 synthesize`). Real data only as a verification package
  (`flowN6 share`, level 1 redacted or level 2 raw from a pure test device) – never as a fixture.
- CI decides, not the maintainer: green validation including the PII gate is mandatory. A human
  only reviews engine code, schema changes and description files with `source.kind: binary`.
- The author is whoever contributes (`authors`); if an agent wrote it, it is listed with its model in `generated_by`.

## Licenses

- Everything in this repo – code, catalog, fixtures, ground truth, findings and documentation: **AGPL-3.0-or-later** (`LICENSE`).
- By contributing you agree that your contribution is published under this license.

### Knowledge from third-party sources (section 11 of the implementation guide)

We port **knowledge, not code**. Anything that is not 100 % clearly permitted is not used –
not even "just to look something up".

**Permitted** (with attribution in `derived_from` and license text in `licenses/third-party/`):
iLEAPP/ALEAPP/RLEAPP/VLEAPP (MIT), Plaso/dfVFS/dfDateTime (Apache-2.0), Autopsy modules (Apache-2.0,
not the TSK core), dissect (AGPL-3.0), ForensicArtifacts/artifacts (Apache-2.0), Velociraptor artifacts
(AGPL-3.0), Kaitai format gallery (check the license per file), vendor documentation, RFCs,
format specifications, papers and blog posts (facts only, no copied text, with source citation).

**Never**, not even as a template: artifact definitions, plugins, documentation, blog articles, reports
or other output of commercial forensic tools, MVT, The Sleuth Kit code, GitHub repos without a license file,
Stack Overflow code without an explicit license, leaks, reverse-engineering dumps, anything under NDA or
government restriction.

Every ported file carries `derived_from` (project, url, path, commit, license, what) and
`status: seed`; `flowN6 validate` rejects it if a field is missing or the source is not listed in
`THIRD_PARTY_LICENSES`. New source: read its license file first and add it to
`docs/decisions/0003-catalog-sources.md`.

## Engine code

For now maintainers only – we do not yet accept external pull requests for engine code (see above);
please open an issue. The rules apply to everyone working on the code:

- Rust edition 2024, `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
- No `unwrap()` outside tests; errors via `thiserror` per crate, `anyhow` only in the CLI.
- No panic on malformed input – a broken image is a normal case.
- New crates only with a justification in the PR and an entry in an ADR (`docs/decisions/`); the license must be on
  the allow list in `tools/third_party_licenses.py`, then run `python3 tools/third_party_licenses.py`.
- The rules from section 10 (privacy and security) are enforced by tests. A PR that
  weakens any of them will not be merged, regardless of its benefit.
- Every step gets an entry in `CHANGELOG.md`.
