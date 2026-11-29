<p align="center">
  <img src="logo/flow.svg" alt="FLOW" width="520">
</p>

<h3 align="center">Forensic Log and Object Workspace</h3>

<p align="center">
  Several standalone forensic tools, integrated into one forensic FLOW.<br>
  From the storage medium to the finding: acquire, process, explore, identify.
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: AGPL-3.0-or-later" src="https://img.shields.io/badge/license-AGPL--3.0--or--later-blue"></a>
  <img alt="Platforms: Windows, Linux" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-informational">
  <img alt="Status: early preview" src="https://img.shields.io/badge/status-early%20preview-yellow">
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust-orange">
  <a href="https://github.com/FLOW-N6/FLOW/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/FLOW-N6/FLOW?label=download"></a>
</p>

> [!NOTE]
> **Early preview.** FLOW is young and evolving quickly, so formats and commands may still change.
> Give it a try and [tell us what you find](https://github.com/FLOW-N6/FLOW/issues). As with any
> forensic tool, verify findings before you use them in a report.

---

## Why FLOW

- **Standalone tools, one workflow.** Every step is a program of its own – use one, or chain all
  of them into a single forensic FLOW.
- **Blazingly fast.** Written in Rust and optimized for performance, from the image reader to the
  viewer.
- **Forensic process built in.** Hashing, verification, provenance down to the source row and
  reproducible, byte-identical results are part of the workflow, not an afterthought.
- **Scalable by design.** From a single phone extraction to cases with many exhibits and millions
  of records – on one workstation or spread over several computers in the lab network.
- **Community driven.** Artifact support lives in readable catalog files that anyone can
  contribute; results are validated against real devices and shared through a validation exchange.
- **Full CLI.** Every function is available on the command line with machine-readable output for
  maximum interoperability with your own tools and pipelines.
- **AI where it matters most.** Agentic search in FLOW Explore and agentic artifact analysis in
  FLOW Identify – always opt-in and under your control.
- **Multi OS.** Windows and Linux (macOS coming soon); portable, no installation required.

## The suite

| Program | What it does |
|---|---|
| **FLOW** | The dashboard: cases, running jobs and the entry point to every other program |
| **FLOW Acquire** | Create and verify disk images (E01, AFF4, raw), logical and live acquisition |
| **FLOW Process** | Run the catalog over an image and build the case – with full provenance |
| **FLOW Explore** | Search, filter and review artifacts, timelines, media and maps; tag, comment, report and export |
| **FLOW Identify** | Agentic analysis of unknown artifacts: proposes new catalog files and checks them against ground truth |

FLOW reads directories, phone extractions, raw/dd, E01, AFF4, AD1, virtual disks and backups, and
understands the common partition schemes, volume managers, encrypted volumes and file systems –
including deleted files.

## Get started

### Download

| Platform | Package |
|---|---|
| **Windows** x64 | [FLOW-portable-windows-x64.zip](https://github.com/FLOW-N6/FLOW/releases/latest/download/FLOW-portable-windows-x64.zip) |
| **Linux** x64 | [FLOW-portable-linux-x64.tar.gz](https://github.com/FLOW-N6/FLOW/releases/latest/download/FLOW-portable-linux-x64.tar.gz) |
| **Linux** ARM64 | [FLOW-portable-linux-arm64.tar.gz](https://github.com/FLOW-N6/FLOW/releases/latest/download/FLOW-portable-linux-arm64.tar.gz) |
| macOS | coming soon |

Checksums: [SHA256SUMS](https://github.com/FLOW-N6/FLOW/releases/latest/download/SHA256SUMS) ·
older versions and release notes: [all releases](https://github.com/FLOW-N6/FLOW/releases).

### First case in three steps

1. **Unpack** the package. No installation, no administrator rights, no open port.
2. **Start `FLOW`**.
3. **New case** → choose the image (folder, phone extraction, E01, raw, AFF4, …) and let it run →
   open the finished case in **FLOW Explore**.

<p align="center">
  <img src="docs/images/flow-explore.png" alt="FLOW Explore: conversation view of messages, synthetic demo data" width="900">
</p>

Notes:

- Linux needs WebKitGTK 4.1 (`libwebkit2gtk-4.1-0`).
- Thumbnails of videos and HEIC pictures need ffmpeg, which is not included (patents on
  H.264/HEVC/AAC in some countries): FLOW offers to download it on Windows or to choose a file; on
  Linux install it with the package manager.
- The command line `flowN6` is part of every package:
  [CLI reference](docs/cli.md).

Build instructions, all CLI steps and details on the desktop programs:
[**Getting started**](docs/getting-started.md).

## Principles

1. Traceability before features. 2. Declaration before code. 3. Determinism. 4. Nothing leaves the
device unchecked. 5. Small and readable. 6. CLI first.

## Contribute

FLOW grows with its catalog. Write a [description file](docs/description-format.md) for an app
you know, let [FLOW Identify](agent/README.md) draft one for you, or share verification results
from real devices. See [CONTRIBUTING.md](CONTRIBUTING.md).

> **Cloning on Windows:** the test fixtures in `catalog/fixtures` mirror real device file systems,
> and some paths are longer than the Windows limit of 260 characters. Enable long paths before
> cloning, otherwise the checkout fails with `Filename too long`:
>
> ```sh
> git config --global core.longpaths true
> ```
>
> Some tools additionally need long paths enabled in Windows itself (`LongPathsEnabled` in the
> registry, requires administrator rights).

## Documentation

[Getting started](docs/getting-started.md) ·
[Architecture](docs/architecture.md) ·
[CLI reference](docs/cli.md) ·
[Description files](docs/description-format.md) ·
[Case file](docs/case-file.md) ·
[Performance](docs/performance.md) ·
[Decisions (ADRs)](docs/decisions/)

## License

AGPL-3.0-or-later ([`LICENSE`](LICENSE)) – for code and catalog (description files, fixtures,
ground truth, findings). Third-party sources and dependencies:
[`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES).

FLOW is provided without any warranty (sections 15 and 16 of the license). Results are aids for
the examiner: verify every finding against the source before you rely on it in a report or in
court.
