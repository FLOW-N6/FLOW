import { useState } from "react";
import { formatCount } from "../format";
import { t } from "../i18n";

/**
 * "Go to row": a row number (1-based, thousands separators allowed) jumps there in a windowed
 * list; `onGo` gets the 0-based position, clamped to the list.
 */
export function GoToRow({ count, onGo }: { count: number; onGo: (index: number) => void }) {
  const [draft, setDraft] = useState("");
  const parse = (v: string) => {
    const digits = v.replace(/[\s'’.,_]/g, "");
    return /^\d+$/.test(digits) ? Number(digits) : NaN;
  };
  const n = parse(draft);
  const invalid = draft.trim() !== "" && !(n >= 1);
  const go = () => {
    if (!(n >= 1) || count < 1) return;
    onGo(Math.min(count, n) - 1);
  };
  return (
    <input
      className="table-filter-input goto-row"
      type="text"
      inputMode="numeric"
      placeholder={t("Row …")}
      aria-label={t("Go to row")}
      title={t("Go to row (1–{n}), Enter", { n: formatCount(Math.max(1, count)) })}
      aria-invalid={invalid}
      disabled={count < 1}
      value={draft}
      onChange={(e) => setDraft(e.currentTarget.value)}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          go();
        } else if (e.key === "Escape") setDraft("");
      }}
    />
  );
}
