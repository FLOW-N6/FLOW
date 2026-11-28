// Designs (palettes) and density of the viewer; design and color mode (light/dark) are independent.
// Same list in `crates/flown6-view/src/launcher.rs` (`DESIGNS`).

import { useEffect, useState } from "react";
import { t } from "./i18n";

export const DESIGNS = ["workbench", "graphit", "precision", "standard", "standard-kontrast", "forensic", "slate", "carbon", "obsidian"] as const;
export type Design = (typeof DESIGNS)[number];
export const DEFAULT_DESIGN: Design = "workbench";

/** Highlight style, independent of design and colour mode: "profesh" (plain) or "nice" (the colours of the logo, styles/nice.css). */
export const STYLES = ["profesh", "nice"] as const;
export type Style = (typeof STYLES)[number];
export const styleLabel = (s: Style): string => (s === "nice" ? "Nice" : "Profesh");
export const isStyle = (v: unknown): v is Style => (STYLES as readonly unknown[]).includes(v);

export function initialStyle(): Style {
  const v = stored("flown6-style");
  return isStyle(v) ? v : "profesh";
}

/** Sets the style on <html> and remembers it. */
export function applyStyle(style: Style) {
  document.documentElement.dataset.style = style;
  try {
    localStorage.setItem("flown6-style", style);
  } catch {
    // without storage it only applies to this session
  }
}

/** Whether descriptions with catalog status "seed" are marked: a dot in the data tree, a badge at the record. */
export const SEED_MARKS = ["show", "hide"] as const;
export type SeedMark = (typeof SEED_MARKS)[number];
export const isSeedMark = (v: unknown): v is SeedMark => (SEED_MARKS as readonly unknown[]).includes(v);
const seedListeners = new Set<() => void>();

export function initialSeedMark(): SeedMark {
  const v = stored("flown6-seed-mark");
  return isSeedMark(v) ? v : "show";
}

/** Sets the choice on <html>, remembers it and re-renders the marks. */
export function applySeedMark(mark: SeedMark) {
  document.documentElement.dataset.seedMark = mark;
  try {
    localStorage.setItem("flown6-seed-mark", mark);
  } catch {
    // without storage it only applies to this session
  }
  for (const f of seedListeners) f();
}

const seedMarkShown = () => document.documentElement.dataset.seedMark !== "hide";

/** True while the seed mark is to be shown; follows the setting. */
export function useSeedMark(): boolean {
  const [shown, setShown] = useState(seedMarkShown);
  useEffect(() => {
    const f = () => setShown(seedMarkShown());
    seedListeners.add(f);
    f();
    return () => {
      seedListeners.delete(f);
    };
  }, []);
  return shown;
}

export const DENSITIES = ["comfortable", "compact", "dense"] as const;
export type Density = (typeof DENSITIES)[number];

export const designLabel = (d: Design): string =>
  ({
    workbench: t("Workbench"),
    graphit: t("Graphite"),
    precision: t("Precision"),
    standard: t("Standard"),
    "standard-kontrast": t("Standard contrast"),
    forensic: t("Forensic"),
    slate: t("Slate"),
    carbon: t("Carbon"),
    obsidian: t("Obsidian")
  })[d];

export const densityLabel = (d: Density): string => ({ comfortable: t("Comfortable"), compact: t("Compact"), dense: t("Dense") })[d];

function stored(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function initialDesign(): Design {
  const v = stored("flown6-design");
  return (DESIGNS as readonly string[]).includes(v ?? "") ? (v as Design) : DEFAULT_DESIGN;
}

export function initialDensity(): Density {
  const v = stored("flown6-density");
  // Without an own choice "Dense" applies: more rows per screen, as needed in the data view.
  return (DENSITIES as readonly string[]).includes(v ?? "") ? (v as Density) : "dense";
}

/** Sets design and density on <html> and remembers them. */
export function applyDesign(design: Design, density: Density) {
  document.documentElement.dataset.design = design;
  document.documentElement.dataset.density = density;
  try {
    localStorage.setItem("flown6-design", design);
    localStorage.setItem("flown6-density", density);
  } catch {
    // without storage it only applies to this session
  }
}
