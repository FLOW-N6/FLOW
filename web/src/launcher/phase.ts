import { t } from "../i18n";

/** Phases of a processing run (`flown6-view/src/runs.rs`, `RunStatus.phase`) in the display language. */
export function phaseLabel(phase: string | null | undefined): string {
  switch (phase) {
    case "catalog":
      return t("Loading catalog");
    case "image":
      return t("Opening image");
    case "carve":
      return t("Carving");
    case "extract":
      return t("Extraction");
    case "untouched":
      return t("Untouched files");
    case "finish":
      return t("Finishing");
    case "media":
      return t("Copying media");
    case "fall":
      return t("Adding exhibit to the case");
    case "portable":
      return t("Creating portable case");
    case "enrich":
      return t("AI enrichment");
    case "embed":
      return t("Embeddings");
    default:
      return "";
  }
}

/** Phase, step and percent in one line, e.g. "Carving · p2 (NTFS) · 37 %"; empty if the phase is unknown. */
export function phaseLine(phase: string | null | undefined, step: string | null | undefined, percent: number | null | undefined): string {
  const label = phaseLabel(phase);
  if (!label) return "";
  const pct = percent !== null && percent !== undefined && (phase === "carve" || phase === "extract" || phase === "media") ? `${percent.toFixed(0)} %` : null;
  return [label, step || null, pct].filter(Boolean).join(" · ");
}
