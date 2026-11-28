# ADR 0073: Program names and README

Date: 2026-11-17 · Status: accepted · extends: 0009 (three programs), 0014/0020/0034 (FLOW)

## Context

The suite grew from one viewer into several programs. Their names had grown with it (Imager,
Processing, Viewer, Analyse, Orchestrator) and did not say that they belong together. The README
described the code base rather than the product.

## Decision

### Names

- The suite is called **FLOW** – *Forensic Log and Object Workspace*.
- Every program carries the suite name and one verb for its task:

  | Program | Task | Executable |
  |---|---|---|
  | **FLOW** | Dashboard: cases, running jobs, starts the other programs | `FLOW` |
  | **FLOW Acquire** | Disk images, logical and live acquisition | `FLOW-Acquire` |
  | **FLOW Process** | Run the catalog over an image, build the case | `FLOW-Process` |
  | **FLOW Explore** | Search, review, report and export a case | `FLOW-Explore` |
  | **FLOW Identify** | Agentic analysis of unknown artifacts | `FLOW-Identify` |

- The command line is **`flowN6`**. Crate names, the data folder and technical identifiers keep
  the lower-case form `flown6` so that paths and package names stay simple.
- Older names (Imager, Processing, Viewer, Analyse, Orchestrator) may remain in code identifiers
  and feature flags (`--features viewer`), but never in the user interface or in user docs.

### README

The README is the product page, not the developer manual:

1. Logo, one-line claim, badges.
2. **Why FLOW** – the strengths in a few bullet points.
3. **The suite** – one table row per program.
4. **Get started** – download, first case through the desktop programs, a screenshot.
5. Principles, how to contribute, documentation, license.

Build instructions, the command line and details live in `docs/` (getting started, CLI reference,
architecture).

## Consequences

- Users see one product with five clearly named parts.
- New programs follow the pattern *FLOW + verb*.
- Developer details move out of the README into `docs/`.
