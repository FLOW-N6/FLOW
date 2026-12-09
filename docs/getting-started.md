# Getting started

This page collects the practical details: building from source, the command line in five
steps and the portable desktop programs. For the overview see the [README](../README.md).

## Build from source

Requirements: Rust ≥ 1.98, Node ≥ 20.19 (or ≥ 22.12) for the frontend, Node ≥ 22.19 for the agent
(`agent/`, runs TypeScript directly).

```sh
(cd web && npm ci && npm run build)
cargo build --release -p flown6-cli
export PATH="$PWD/target/release:$PATH"
```

## The command line in five steps

```sh
# 1. Run the catalog against an image
#    Image: directory, FFS as tar/zip, raw/dd, E01, AFF4, AD1, VMDK/VHD/VHDX/VDI/QCOW2, iTunes or adb backup
flowN6 run --image catalog/fixtures/com.example.chat/14.3.2 --catalog catalog --out fall/case.db
#    → fall/case.db (case file) and fall/run.json (run report: hits, errors, untouched files)

# 2. Copy media byte-identically into the media store (optional)
flowN6 extract fall/case.db --image catalog/fixtures/com.example.chat/14.3.2

# 3. View – server on 127.0.0.1, browser opens
flowN6 view fall/case.db
#    Without a case file: case selection. Create a case by click: flowN6 view --app processing --catalog catalog
#    Overview of cases and runs: ./start-flow.sh  (= tools/start-view.sh --app flow; Windows: start-flow.cmd)

# 4. Export
flowN6 export fall/case.db --format jsonl   --out fall/artifacts.jsonl
flowN6 export fall/case.db --format parquet --out fall/parquet/
flowN6 export fall/case.db --format case    --out fall/case.jsonld    # CASE/UCO JSON-LD
flowN6 export fall/case.db --format html    --out fall/html/          # static viewer (sql.js)
```

`--catalog` can be preset via `FLOWN6_CATALOG`. Every command supports `--json`
(machine-readable, see [`cli.md`](cli.md)) and runs without terminal interaction –
except `contribute`, `pr`, the confirmations of `share` and `truth extract`, the password prompts of
`node browser` and `mcp` (stdin is its protocol); see the contract in [`cli.md`](cli.md).

## Desktop programs (portable, no browser)

`desktop/` contains FLOW as five standalone programs (Tauri), each in its own window,
**without a web server and without an open port**, no installation needed:

| Program | Task | Network |
|---|---|---|
| `FLOW` | Dashboard for admin and lab workstations: cases with key figures (read-only), running and finished processing runs with progress, launches the other programs | none |
| `FLOW Acquire` (`FLOW-Acquire.exe`) | Create a disk image of a storage medium, logical and live acquisition (also as a section in FLOW); on Windows with administrator rights | none |
| `FLOW Process` (`FLOW-Process.exe`) | Run the catalog over an image, new case | none |
| `FLOW Explore` (`FLOW-Explore.exe`) | Open and explore cases, reports; can start neither a run nor the agent | none |
| `FLOW Identify` (`FLOW-Identify.exe`) | Agentic artifact search: the agent examines unsupported artifacts and proposes a new description file (guided mode of `flowN6 contribute`) | only the chosen level: *local only* (local model) or *model only* (exactly the provider's host) |

Unpack the portable ZIP (`desktop/build.sh portable` or the release artifact
`FLOW-portable-…-windows-x64.zip`) and start the program you want. It ships Node and
the bundled agent. The UI is available in 25 languages (default English; all except English
and German machine-translated, [ADR 0066](decisions/0066-languages-and-in-app-help.md)), with
hover explanations and help via F1; language and theme apply to all programs. Details:
[`desktop/README.md`](../desktop/README.md), [ADR 0006](decisions/0006-desktop-app.md),
[ADR 0007](decisions/0007-analyse-in-app.md), [ADR 0009](decisions/0009-three-programs.md),
[ADR 0014](decisions/0014-flow.md), [ADR 0021](decisions/0021-creating-disk-images.md).

Without a desktop build, every program starts in the browser: `./start-flow.sh` (same as `tools/start-view.sh --app flow`;
on Windows without Git Bash `start-flow.cmd`, also by double-click, or `tools\start-flow.ps1`)
(or `--app processing`, `--app imager`, `--app agent`; without `--app`: FLOW Explore).

### Sharing a case

"Share …" in FLOW (or `flowN6 portable case.db --out <folder>`) builds a folder with the case
file, all media and FLOW Explore that runs without the image and without installation
([ADR 0032](decisions/0032-portable-case.md)).

### Voice messages and foreign-language chats

**Settings › AI services …** in FLOW (off by default) transcribes and translates via a service
you already run, a FLOW computer with a graphics card in the network, or models downloaded to
this computer; results appear marked as enriched in FLOW Explore
([ADR 0071](decisions/0071-ai-transcription-and-translation.md)).

## Further reading

- [Architecture: what lives where](architecture.md)
- [Writing description files](description-format.md) – readable in an hour
- [Creating catalog files without `contribute`](catalog-authoring.md) – for your own agent frameworks and manual work
- [CLI reference and JSON output](cli.md)
- [Case file format](case-file.md)
- [Large cases: measurement method and numbers](performance.md)
- [Contributing, license rules](../CONTRIBUTING.md) · [Starting the agent](../agent/README.md)
- [Decisions](decisions/) – ADR 0000 is the implementation guide
