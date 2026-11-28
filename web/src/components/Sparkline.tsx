import { useRef, useState } from "react";
import type { Histogram } from "../adapter";
import { formatDate, formatDayMonth } from "../format";
import { t, tn } from "../i18n";

export type Range = { from: number; to: number } | null;

/**
 * Time course above the table, the same in every view: bars; dragging selects a time range, a click
 * clears it. Outliers that were cut off (`before`/`after`) are named below; `label` is an optional
 * note in the middle of the axis line (e.g. "12 of 40 chats").
 */
export function Sparkline({ hist, label, range, onRange }: {
  hist: (Histogram & { before?: number; after?: number }) | null;
  label?: string;
  range: Range;
  onRange: (r: Range) => void;
}) {
  const chart = useRef<HTMLButtonElement>(null);
  const [drag, setDrag] = useState<{ start: number; current: number } | null>(null);
  const moved = useRef(false);
  const base = "workspace-sparkline";
  const min = hist?.min ?? null;
  const max = hist?.max ?? null;
  const counts = hist?.counts ?? [];
  const peak = Math.max(1, ...counts);
  // Day + month only when the range stays within one year; otherwise the year is needed to read it.
  const year = (ms: number) => formatDate(ms).split(".").pop();
  const sameYear = min !== null && max !== null && year(min) === year(max);
  const edge = (ms: number) => (sameYear ? formatDayMonth(ms) : formatDate(ms));
  const startLabel = min !== null ? edge(min) : "–";
  const endLabel = max !== null ? edge(max) : "–";

  const toX = (clientX: number) => {
    const r = chart.current!.getBoundingClientRect();
    return Math.min(100, Math.max(0, ((clientX - r.left) / r.width) * 100));
  };
  const toTime = (x: number) => (min === null || max === null ? 0 : Math.round(min + (x / 100) * (max - min)));
  const fromTime = (t: number) => (min === null || max === null || max === min ? 0 : ((t - min) / (max - min)) * 100);

  const selection = range && min !== null ? { x: fromTime(range.from), w: Math.max(fromTime(range.to) - fromTime(range.from), 0.6) } : null;

  const svg = (
    <svg className={`${base}__svg`} viewBox="0 0 100 32" preserveAspectRatio="none" aria-hidden="true">
      {drag && Math.abs(drag.current - drag.start) > 0.5 ? (
        <rect className={`${base}__selection ${base}__selection--dragging`} x={Math.min(drag.start, drag.current)} y="0" width={Math.abs(drag.current - drag.start)} height="32" />
      ) : null}
      {selection ? <rect className={`${base}__selection`} x={selection.x} y="0" width={selection.w} height="32" /> : null}
      {counts.map((c, i) =>
        c > 0 ? <rect key={i} className={`${base}__bar`} x={(i * 100) / counts.length} y={32 - Math.max(1.2, (c / peak) * 31)} width={(100 / counts.length) * 0.82} height={Math.max(1.2, (c / peak) * 31)} /> : null
      )}
    </svg>
  );

  const button = (
    <button
      ref={chart}
      type="button"
      className={`${base}__chart`}
      aria-label={t("Timeline {start} to {end} — drag to select a range, click to clear it", { start: startLabel, end: endLabel })}
      title={t("Timeline {start} – {end} (drag: range, click: clear)", { start: startLabel, end: endLabel })}
      onPointerDown={(e) => {
        if (e.button !== 0 || min === null) return;
        moved.current = false;
        const x = toX(e.clientX);
        setDrag({ start: x, current: x });
        e.currentTarget.setPointerCapture?.(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (!drag) return;
        const x = toX(e.clientX);
        if (Math.abs(x - drag.start) > 0.5) moved.current = true;
        setDrag({ ...drag, current: x });
      }}
      onPointerUp={(e) => {
        if (!drag) return;
        const x = toX(e.clientX);
        setDrag(null);
        if (moved.current) {
          const [a, b] = [Math.min(drag.start, x), Math.max(drag.start, x)];
          onRange({ from: toTime(a), to: toTime(b) + 1 });
        }
      }}
      onPointerCancel={() => setDrag(null)}
      onClick={() => {
        if (!moved.current && range) onRange(null);
      }}
    >
      {svg}
    </button>
  );

  // Outliers that are not drawn stay named: nothing disappears silently.
  const hidden: string[] = [];
  if (hist?.before) hidden.push(tn(hist.before, "{n} object before {date} not drawn", "{n} objects before {date} not drawn", { date: startLabel }));
  if (hist?.after) hidden.push(tn(hist.after, "{n} object after {date} not drawn", "{n} objects after {date} not drawn", { date: endLabel }));

  return (
    <div className="workspace-sparkline">
      <div className="workspace-sparkline__lead">
        <span className="st-k">{range ? t("Period") : t("Time distribution")}</span>
        <span className="st-mono">{range ? `${formatDate(range.from)} – ${formatDate(range.to)}` : min !== null && max !== null ? `${formatDate(min)} – ${formatDate(max)}` : "–"}</span>
      </div>
      {button}
      <div className="workspace-sparkline__meta">
        <span>{startLabel}</span>
        {hidden.length ? <span className="workspace-sparkline__hidden">{hidden.join(" · ")}</span> : label ? <span>{label}</span> : null}
        <span>{endLabel}</span>
      </div>
    </div>
  );
}
