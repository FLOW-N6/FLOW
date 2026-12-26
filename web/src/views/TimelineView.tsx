import { quietColumns } from "../present";
import { setUrlRecord } from "../urlState";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, type ArtifactDetail, type Lanes } from "../adapter";
import { calendar, formatCount, formatDate, zonedToUtc } from "../format";
import { deletedRowMark, timelineColumns } from "../model";
import { useListColumn } from "../components/ListHits";
import { scopeLabel, useApp } from "../state";
import { cachedDetail, columnFilterQuery, histogramOutliers, isAbort, loadDetail, prefetchDetails, useEvents } from "../hooks";
import { DataTable, type Sort } from "../components/DataTable";
import { OriginBlock, RecordDetails, ViewerHeader } from "../components/RecordViewer";
import { ExportMenu, FilterToggle, WorkspaceToolbar } from "../components/Toolbar";
import { ViewerLayout } from "../components/ViewerLayout";
import { LoadError, useDelayed } from "../components/Busy";
import { NoHits } from "../components/NoHits";
import { locale, t, tn } from "../i18n";
import { formatDuration } from "../readable";

const DAY = 86_400_000;
type Zoom = "all" | "year" | "month" | "week" | "day";
const ZOOMS: Array<[Zoom, number | null]> = [
  ["all", null],
  ["year", 365 * DAY],
  ["month", 31 * DAY],
  ["week", 7 * DAY],
  ["day", DAY]
];

/** Label of the zoom level; "day" (time unit) via Intl, since the key "Tag" already means the marking. */
function zoomLabel(z: Zoom): string {
  if (z === "all") return t("Total");
  let s: string | undefined;
  try {
    s = new Intl.DisplayNames([locale()], { type: "dateTimeField" }).of(z === "week" ? "weekOfYear" : z);
  } catch {
    s = undefined;
  }
  if (!s) s = { year: "Jahr", month: "Monat", week: "Woche", day: "Tag" }[z];
  return s.charAt(0).toLocaleUpperCase(locale()) + s.slice(1);
}

const months = () => [t("Jan"), t("Feb"), t("Mar"), t("Apr"), t("May"), t("Jun"), t("Jul"), t("Aug"), t("Sep"), t("Oct"), t("Nov"), t("Dec")];

/** Axis label in the display zone. */
function ticks(from: number, to: number): Array<{ t: number; label: string }> {
  const span = to - from;
  const out: Array<{ t: number; label: string }> = [];
  const c = calendar(from);
  const monthNames = months();
  if (span > 60 * DAY) {
    // Step size in months so that it stays at around a dozen labels – even across
    // decades (a 1970 timestamp next to current ones is common). From one year on only the year.
    const monthsSpan = span / (30.44 * DAY);
    const step = [1, 3, 6, 12, 24, 60, 120, 240, 600, 1200].find((s) => monthsSpan / s <= 14) ?? 1200;
    // Months counted continuously (year × 12 + month − 1); first step after the start.
    let k = Math.ceil((c.y * 12 + c.m) / step) * step;
    for (let i = 0; i < 400; i += 1, k += step) {
      const y = Math.floor(k / 12);
      const m = (((k % 12) + 12) % 12) + 1;
      const ts = zonedToUtc(y, m, 1);
      if (ts >= to) break;
      out.push({ t: ts, label: step >= 12 ? String(y) : `${monthNames[m - 1]} ${y}` });
    }
  } else if (span > 2 * DAY) {
    const step = span > 20 * DAY ? 7 : 1;
    for (let i = 1; i < 400; i += step) {
      const ts = zonedToUtc(c.y, c.m, c.d + i);
      if (ts >= to) break;
      const k = calendar(ts);
      out.push({ t: ts, label: t("{d}/{m}", { d: k.d, m: k.m }) });
    }
  } else {
    for (let i = 1; i < 400; i += 1) {
      const ts = zonedToUtc(c.y, c.m, c.d, c.h + i * 3);
      if (ts >= to) break;
      out.push({ t: ts, label: `${String(calendar(ts).h).padStart(2, "0")}:00` });
    }
  }
  return out;
}

function LanesPlot({ data, loading, window, range, rangeCount, onRange }: {
  data: Lanes | null;
  /** The tracks of the shown span are on the way: `data` still belongs to another one. */
  loading: boolean;
  window: { from: number; to: number };
  /** Period chosen for the table: drawn as a band over the tracks. */
  range: { from: number; to: number } | null;
  /** Events of the table in that period; null while unknown. */
  rangeCount: number | null;
  onRange: (r: { from: number; to: number }) => void;
}) {
  const { meta } = useApp();
  // Numbers of the previous span go only when the answer takes longer; without any data at once
  // ("0 events" would read as a result).
  const slow = useDelayed(loading);
  const unknown = loading && (slow || !data);
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(780);
  const [drag, setDrag] = useState<{ a: number; b: number } | null>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setWidth(Math.max(400, el.clientWidth)));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const left = 168;
  // Room at the right end of each track for its number of events.
  const right = width - 76;
  const top = 24;
  const lanes = meta.groups;
  const laneH = 22;
  const blockH = 44 + lanes.length * laneH;
  const activityH = 60;
  const height = top + blockH + activityH + 10;
  const span = Math.max(1, window.to - window.from);
  const x = (t: number) => left + ((t - window.from) / span) * (right - left);
  const buckets = data?.buckets ?? 1;
  const bw = (right - left) / buckets;

  const totals = new Array(buckets).fill(0) as number[];
  let sum = 0;
  for (const arr of Object.values(data?.lanes ?? {}))
    arr.forEach((n, i) => {
      sum += n;
      totals[i] += n;
    });
  const maxTotal = Math.max(1, ...totals);
  const perBucket = span / buckets;
  const bucketLabel = perBucket >= DAY ? t("{n} day(s)", { n: Math.max(1, Math.round(perBucket / DAY)) }) : t("{n} h", { n: Math.max(1, Math.round(perBucket / 3_600_000)) });

  const toTime = (clientX: number) => {
    const r = box.current?.getBoundingClientRect();
    if (!r) return window.from;
    const px = Math.min(right, Math.max(left, clientX - r.left));
    return window.from + ((px - left) / (right - left)) * span;
  };

  // The band: what is being dragged, otherwise the chosen period as far as it lies in the view.
  const sel = drag ? { from: Math.min(drag.a, drag.b), to: Math.max(drag.a, drag.b) } : range;
  const band =
    sel && sel.to > window.from && sel.from < window.to && sel.to > sel.from
      ? { ...sel, x: x(Math.max(sel.from, window.from)), w: Math.max(2, x(Math.min(sel.to, window.to)) - x(Math.max(sel.from, window.from))) }
      : null;

  return (
    <div
      className={loading ? "tl-lanes__plot tl-lanes__plot--loading" : "tl-lanes__plot"}
      aria-busy={loading}
      role="img"
      aria-label={t("Timeline")}
      ref={box}
      onPointerDown={(e) => {
        const t = toTime(e.clientX);
        setDrag({ a: t, b: t });
        (e.currentTarget as HTMLDivElement).setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => drag && setDrag({ ...drag, b: toTime(e.clientX) })}
      onPointerUp={() => {
        if (drag && Math.abs(drag.b - drag.a) > span / 200) onRange({ from: Math.min(drag.a, drag.b), to: Math.max(drag.a, drag.b) });
        setDrag(null);
      }}
      onPointerCancel={() => setDrag(null)}
    >
      <svg className="tl-lanes__svg" width={width} height={height}>
        {ticks(window.from, window.to).map((tk) => (
          <g key={tk.t}>
            <line className="tl-lanes__grid" x1={x(tk.t)} x2={x(tk.t)} y1={20} y2={height - 4} />
            <text className="tl-lanes__tick" textAnchor="start" x={x(tk.t)} y={15}>
              {tk.label}
            </text>
          </g>
        ))}
        <g>
          <rect className="tl-lanes__block" height={blockH - 6} width={width} x={0} y={top} />
          <rect fill="var(--accent, #2563eb)" height={8} rx={2} width={8} x={10} y={top + 9} />
          <text className="tl-lanes__device" x={24} y={top + 17}>
            {scopeLabel(meta)}
            <tspan className="tl-lanes__device-sub" dx={8}>
              {unknown ? t("Loading …") : tn(sum, "{n} event in view", "{n} events in view", { n: formatCount(sum) })}
            </tspan>
          </text>
          {lanes.map((g, li) => {
            const base = top + 45 + li * laneH;
            const arr = data?.lanes[g.key] ?? [];
            const max = Math.max(1, ...arr);
            const laneSum = arr.reduce((a, b) => a + b, 0);
            let d = "";
            arr.forEach((n, i) => {
              if (n <= 0) return;
              const h = Math.max(2, (n / max) * (laneH - 6));
              d += `M${(left + i * bw).toFixed(1)} ${base}h${Math.max(1.2, bw - 0.6).toFixed(1)}v-${h.toFixed(1)}h-${Math.max(1.2, bw - 0.6).toFixed(1)}z`;
            });
            return (
              <g key={g.key}>
                <circle className="tl-lanes__dot" data-group={g.key} cx={15} cy={base - 5} r={3.5} />
                <text className={laneSum ? "tl-lanes__lane" : "tl-lanes__lane tl-lanes__lane--zero"} textAnchor="start" x={26} y={base - 1}>
                  {g.label}
                </text>
                <line className="tl-lanes__base" x1={left} x2={right} y1={base} y2={base} />
                {d ? <path className="tl-lanes__bars" data-group={g.key} d={d} /> : null}
                <text className={laneSum ? "tl-lanes__lane tl-lanes__lane-count" : "tl-lanes__lane tl-lanes__lane-count tl-lanes__lane-count--zero"} textAnchor="end" x={width - 12} y={base - 1}>
                  {unknown ? "–" : formatCount(laneSum)}
                </text>
              </g>
            );
          })}
        </g>
        <g>
          <circle className="tl-lanes__dot" data-group="all" cx={15} cy={height - 26} r={3.5} />
          <text className="tl-lanes__lane" textAnchor="start" x={26} y={height - 22}>
            {t("Activity per {unit}", { unit: bucketLabel })}
          </text>
          {totals.map((n, i) => {
            if (!n) return null;
            const h = (n / maxTotal) * (activityH - 12);
            return <rect key={i} fill="var(--accent, #2563eb)" opacity={0.75} x={left + i * bw} y={height - 10 - h} width={Math.max(1.2, bw - 0.8)} height={h} />;
          })}
        </g>
        {band ? <rect className={drag ? "tl-lanes__gap-area" : "tl-lanes__gap-area tl-lanes__band"} x={band.x} y={20} width={band.w} height={height - 24} /> : null}
      </svg>
      {band ? (
        <span className="st-pill st-pill--acc tl-lanes__band-label" style={band.x + 260 > width ? { right: Math.max(0, width - band.x - band.w) } : { left: band.x }}>
          {[t("Selection"), formatDuration((band.to - band.from) / 1000), !drag && rangeCount !== null ? tn(rangeCount, "{n} event", "{n} events", { n: formatCount(rangeCount) }) : ""].filter(Boolean).join(" · ")}
        </span>
      ) : null}
    </div>
  );
}

/** Viewport, zoom level and last loaded tracks of the timeline; survive switching to an entry's
 *  details, so going back shows the tracks at once instead of loading them again. */
type LanesState = { view: { from: number; to: number }; zoom: Zoom; hidden: { before: number; after: number } | null; data?: { lanes: Lanes; key: string } };

function LanesViewer({ range, rangeCount, onRange, onCollapse, saved }: { range: { from: number; to: number } | null; rangeCount: number | null; onRange: (r: { from: number; to: number } | null) => void; onCollapse: () => void; saved: { current: LanesState | null } }) {
  const { meta, baseQuery, countVersion } = useApp();
  const [data, setData] = useState<Lanes | null>(() => saved.current?.data?.lanes ?? null);
  /** Request the shown tracks belong to. */
  const [dataKey, setDataKey] = useState(() => saved.current?.data?.key ?? "");
  const [lanesError, setLanesError] = useState<string | null>(null);
  /** Bumped by "Try again" after a failed load of the tracks. */
  const [lanesAttempt, setLanesAttempt] = useState(0);
  const min = meta.timeMin ?? Date.now() - 365 * DAY;
  const max = (meta.timeMax ?? Date.now()) + 1;
  const [view, setView] = useState(() => saved.current?.view ?? { from: min, to: max });
  const [zoom, setZoom] = useState<Zoom>(() => saved.current?.zoom ?? "all");
  const first = useRef(saved.current === null);
  // Far outliers (one date of 1970, expiry dates decades ahead) would stretch the axis until every
  // track looks empty: at "Total" the axis shows the range that holds the data, and what is left
  // out is named (`hidden`); "show all" switches the rule off.
  const [hidden, setHidden] = useState<{ before: number; after: number } | null>(() => saved.current?.hidden ?? null);
  const trim = useRef({ on: saved.current === null, rounds: 0 });
  useEffect(() => {
    saved.current = { ...saved.current, view, zoom, hidden };
  }, [view, zoom, hidden]);

  // Other filters, other events: what was left out before is counted anew.
  const filterKey = JSON.stringify(baseQuery);
  const lastFilter = useRef(filterKey);
  useEffect(() => {
    if (lastFilter.current === filterKey) return;
    lastFilter.current = filterKey;
    // The axis stays; the numbers of the events outside it belong to the previous filters.
    if (!hidden) return;
    setHidden(null);
    trim.current = { on: true, rounds: 0 };
    setView({ from: min, to: max });
  }, [filterKey]);

  const lanesQuery = { ...baseQuery, from: Math.floor(view.from), to: Math.ceil(view.to), buckets: 140 };
  const lanesKey = `${JSON.stringify(lanesQuery)}|${countVersion}`;
  useEffect(() => {
    const q = lanesQuery;
    const key = lanesKey;
    // Back from an entry's details with the same window: the tracks are still current.
    if (saved.current?.data?.key === key) return;
    let alive = true;
    const ac = new AbortController();
    setLanesError(null);
    api.lanes(q, ac.signal).catch((e: Error) => {
      // Stays on screen in place of the tracks: empty tracks would read as "no events".
      if (alive && !isAbort(e)) setLanesError(e.message);
      return null;
    }).then((d) => {
      if (!alive || !d) return;
      setData(d);
      setDataKey(key);
      if (saved.current) saved.current.data = { lanes: d, key };
      // On first load set to the actual range of all timeline fields.
      if (first.current && d.min !== null && d.max !== null && (d.min < view.from || d.max >= view.to)) {
        first.current = false;
        setView({ from: d.min, to: d.max + 1 });
        return;
      }
      first.current = false;
      if (trim.current.on && trim.current.rounds < 3) {
        const counts = new Array(d.buckets).fill(0) as number[];
        for (const arr of Object.values(d.lanes)) arr.forEach((n, i) => (counts[i] += n));
        const cut = histogramOutliers({ min: Math.floor(view.from), max: Math.ceil(view.to) - 1, counts });
        if (cut) {
          trim.current.rounds += 1;
          setHidden((h) => ({ before: (h?.before ?? 0) + cut.before, after: (h?.after ?? 0) + cut.after }));
          setView({ from: cut.from, to: cut.to });
          return;
        }
      }
      trim.current.on = false;
    });
    return () => {
      alive = false;
      ac.abort();
    };
  }, [view, baseQuery, countVersion, lanesAttempt]);

  const applyZoom = (z: Zoom, len: number | null, all = false) => {
    setZoom(z);
    setHidden(null);
    trim.current = { on: len === null && !all, rounds: 0 };
    if (len === null) setView({ from: data?.min ?? min, to: (data?.max ?? max - 1) + 1 });
    else {
      const c = range ? (range.from + range.to) / 2 : (view.from + view.to) / 2;
      setView({ from: c - len / 2, to: c + len / 2 });
    }
  };
  const shift = (dir: number) => {
    const len = view.to - view.from;
    setView({ from: view.from + dir * len, to: view.to + dir * len });
  };

  return (
    <div className="viewer-frame">
      <ViewerHeader title={t("Timeline")} subtitle={t("Tracks per category · drag to select the table’s time range")} onCollapse={onCollapse} navLabel={t("Previous/next entry")} />
      <div className="viewer-tab-bar" role="tablist" aria-label={t("Viewer tabs")}>
        <button type="button" role="tab" aria-selected className="viewer-tab viewer-tab--active">
          {t("Timeline")}
        </button>
      </div>
      <div className="viewer-frame__body" role="tabpanel">
        <div className="timeline-lanes-viewer">
          <section className="tl-lanes tl-lanes--side" aria-label={t("Timeline with tracks")}>
            <div className="tl-lanes__toolbar tl-bar" role="group" aria-label={t("Timeline: range and tracks")}>
              <div className="st-seg" role="group" aria-label={t("Zoom level")}>
                {ZOOMS.map(([z, len]) => (
                  <button key={z} type="button" aria-pressed={zoom === z} onClick={() => applyZoom(z, len)}>
                    {zoomLabel(z)}
                  </button>
                ))}
              </div>
              <div className="st-seg" role="group" aria-label={t("Previous/next entry")}>
                <button type="button" aria-label={t("Back")} title={t("Back")} onClick={() => shift(-1)}>
                  ‹
                </button>
                <button type="button" aria-label={t("Forward")} title={t("Forward")} onClick={() => shift(1)}>
                  ›
                </button>
              </div>
              <span className="st-mono tl-bar__window" title={t("Shown time span")}>
                {formatDate(view.from)} – {formatDate(view.to)}
              </span>
              {/* The same as dragging over the whole plot, for the keyboard. */}
              <button type="button" className="st-btn" title={t("Limits the table to the shown time span; zoom and move it with the buttons before.")} onClick={() => onRange({ from: view.from, to: view.to })}>
                {t("Use as period")}
              </button>
              {range ? (
                <>
                  <span className="tl-bar__divider" aria-hidden="true" />
                  <span className="st-mut tl-bar__label">{t("Period")}</span>
                  <strong className="st-mono tl-bar__period">
                    {formatDate(range.from)} – {formatDate(range.to)}
                  </strong>
                  <button type="button" className="st-btn" onClick={() => onRange(null)} title={t("Clear table period")}>
                    {t("Clear period")}
                  </button>
                </>
              ) : null}
            </div>
            <div className="tl-lanes__scroll">
              {lanesError ? (
                <LoadError variant="block" message={lanesError} onRetry={() => setLanesAttempt((n) => n + 1)} />
              ) : (
                <LanesPlot data={data} loading={dataKey !== lanesKey} window={view} range={range} rangeCount={rangeCount} onRange={onRange} />
              )}
              <div className="tl-lanes__legend">
                <span className="tl-lanes__legend-note">{t("Drag to select the table’s period.")}</span>
                {hidden && (hidden.before || hidden.after) ? (
                  <span className="tl-lanes__legend-note tl-lanes__hidden">
                    {[
                      hidden.before ? tn(hidden.before, "{n} event before {date} not drawn", "{n} events before {date} not drawn", { date: formatDate(view.from) }) : "",
                      hidden.after ? tn(hidden.after, "{n} event after {date} not drawn", "{n} events after {date} not drawn", { date: formatDate(view.to) }) : ""
                    ]
                      .filter(Boolean)
                      .join(" · ")}{" "}
                    <button type="button" className="reports-link-button" onClick={() => applyZoom("all", null, true)}>
                      {t("Show all")}
                    </button>
                  </span>
                ) : null}
                <span className="tl-lanes__legend-note">{t("All datetime fields of the timeline (views.timeline) – entries without a time appear only in the data view.")}</span>
              </div>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}

function RecordSide({ id, onBack, onCollapse }: { id: number; onBack: () => void; onCollapse: () => void }) {
  const { annotationVersion, meta } = useApp();
  // Through the shared detail cache: a prefetched neighbour (arrow keys) shows without a round trip.
  const [record, setRecord] = useState<ArtifactDetail | null>(() => cachedDetail(id, annotationVersion) ?? null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setError(null);
    const hit = cachedDetail(id, annotationVersion);
    if (hit) {
      setRecord(hit);
      return;
    }
    let alive = true;
    if (record?.id !== id) setRecord(null);
    const { promise, release } = loadDetail(id, annotationVersion);
    promise
      .then((r) => alive && setRecord(r))
      .catch((e: Error) => {
        if (!alive || isAbort(e)) return;
        setRecord(null);
        setError(e.message);
      });
    return () => {
      alive = false;
      release();
    };
  }, [id, annotationVersion]);
  const d = record ? meta.descriptions.find((x) => x.id === record.descriptionId) : undefined;
  return (
    <div className="viewer-frame">
      <ViewerHeader title={d?.title ?? t("Entry")} subtitle={record?.path} onCollapse={onCollapse} />
      <div className="viewer-tab-bar" role="tablist" aria-label={t("Viewer tabs")}>
        <button type="button" role="tab" aria-selected={false} className="viewer-tab" onClick={onBack}>
          {t("Timeline")}
        </button>
        <button type="button" role="tab" aria-selected className="viewer-tab viewer-tab--active">
          {t("Details")}
        </button>
      </div>
      <div className="viewer-frame__body" role="tabpanel">
        {record ? (
          <>
            <RecordDetails record={record} d={d} />
            <OriginBlock path={record.path} sourceSha256={record.sourceSha256} d={d} detail={record} />
          </>
        ) : error ? (
          <div className="viewer-card" role="alert">
            <p>{t("Could not load entry: {error}", { error })}</p>
          </div>
        ) : null}
      </div>
    </div>
  );
}

export function TimelineView() {
  const listColumn = useListColumn();
  const { meta, baseQuery, annotationVersion, toast, noteRecordOpened } = useApp();
  const [sort, setSort] = useState<Sort>(null);
  const [filters, setFilters] = useState<Record<string, string>>({});
  const [showFilters, setShowFilters] = useState(false);
  const [range, setRange] = useState<{ from: number; to: number } | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [showRecord, setShowRecord] = useState(false);
  const [collapsed, setCollapsed] = useState(false);
  const lanesState = useRef<LanesState | null>(null);
  const columns = useMemo(() => quietColumns(timelineColumns(meta), meta), [meta]);
  const query = useMemo(
    () => ({ ...baseQuery, sort: sort ? `${sort.key}.${sort.dir}` : undefined, from: range ? Math.floor(range.from) : undefined, to: range ? Math.ceil(range.to) : undefined, ...columnFilterQuery(filters, new Set(["ts"])) }),
    [baseQuery, sort, range, filters]
  );
  const { rows, total, loadMore, loading, error: eventsError, retry: retryEvents } = useEvents(query, annotationVersion);
  const key = (r: { id: number; field?: string }) => `${r.id}:${r.field ?? ""}`;
  const now = useMemo(() => Date.now(), [rows]);
  const isFuture = (r: { t?: number | null; ts: number | null }) => (r.t ?? r.ts ?? 0) > now;
  const selectedIndex = selected === null ? -1 : rows.findIndex((r) => key(r) === selected);
  const selectedRow = selectedIndex >= 0 ? rows[selectedIndex] : undefined;
  // The entries next to the selected one load in the background: arrow keys then show them at once.
  const prevId = selectedIndex > 0 ? rows[selectedIndex - 1]!.id : undefined;
  const nextId = selectedIndex >= 0 ? rows[selectedIndex + 1]?.id : undefined;
  useEffect(() => {
    if (!showRecord || selectedIndex < 0) return;
    const timer = window.setTimeout(() => prefetchDetails([nextId, prevId], annotationVersion), 150);
    return () => window.clearTimeout(timer);
  }, [showRecord, selectedIndex, prevId, nextId, annotationVersion]);
  // Stable between renders (a click selects a row): the table measures its rows again whenever `columns` changes.
  const tableColumns = useMemo(
    () => [
      ...(listColumn ? [listColumn] : []),
      ...columns.map((c) => ({
        ...c,
        filterPlaceholder: c.date ? t("DD.MM.YYYY") : undefined,
        // The time field as a mark; an event after today (e.g. an expiry date) is named as such.
        render:
          c.key === "field"
            ? (r: (typeof rows)[number]) => (
                <>
                  <span className="time-field" title={r.field}>{c.value(r)}</span>
                  {isFuture(r) ? <span className="time-field time-field--future">{t("Future")}</span> : null}
                </>
              )
            : undefined
      }))
    ],
    [listColumn, columns, now]
  );

  // The server's CSV export (`/api/artifacts/export.csv`) delivers artifacts, not events: time range,
  // column filters and sorting apply to the primary time; it does not know "time field" (neither filter nor sorting).
  const fieldActive = Boolean(filters.field?.trim()) || sort?.key === "field";
  const exportLabel = fieldActive ? t("Export records in the time range (without time-field filter and sorting)") : t("Export records in period");
  const exportCsv = () => {
    const { field: _field, ...exportFilters } = filters;
    const q = {
      ...baseQuery,
      timed: 1,
      from: query.from,
      to: query.to,
      sort: sort && sort.key !== "field" ? `${sort.key}.${sort.dir}` : undefined,
      ...columnFilterQuery(exportFilters, new Set(["ts"]))
    };
    api
      .downloadCsv(q, columns.filter((c) => c.key !== "field").map((c) => ({ key: c.key, label: c.label })))
      .catch((e: Error) => toast(e.message));
  };

  const own = [
    ...Object.entries(filters)
      .filter(([, v]) => v.trim())
      .map(([k, v]) => `${columns.find((c) => c.key === k)?.label ?? k} “${v.trim()}”`),
    ...(range ? [t("Period {from} – {to}", { from: formatDate(range.from), to: formatDate(range.to) })] : [])
  ];
  const main = (
    <>
      <WorkspaceToolbar
        where={
          <>
            <span className="workspace-toolbar__pill" title={t("Timeline across all time fields · {name} · image hash {hash}", { name: meta.name, hash: meta.meta.image_hash || "–" })}>
              {t("Timeline")}
            </span>
            <span className="timeline-scope">{t("all time fields")}</span>
            {range ? (
              <button type="button" className="filter-chip filter-chip--active" aria-pressed onClick={() => setRange(null)}>
                {t("Period {from} – {to}", { from: formatDate(range.from), to: formatDate(range.to) })} ✕
              </button>
            ) : null}
          </>
        }
        what={
          loading && rows.length === 0
            ? t("Loading …")
            : eventsError
            ? t("{shown} of {total} events", { shown: "–", total: "–" })
            : t("{shown} of {total} events", { shown: formatCount(rows.length), total: formatCount(total) })
        }
      >
        <FilterToggle on={showFilters} active={own.length} onToggle={() => setShowFilters(!showFilters)} />
        <ExportMenu label={exportLabel} onExport={exportCsv} />
      </WorkspaceToolbar>
      <div className="timeline-grid-wrapper">
        {eventsError && !loading ? <LoadError message={eventsError} onRetry={retryEvents} /> : null}
        <DataTable
          rows={rows}
          total={total}
          loading={loading}
          noHits={
            eventsError ? null : (
              <NoHits
                title={t("No events match.")}
                own={own}
                onClearOwn={() => {
                  setFilters({});
                  setRange(null);
                }}
              />
            )
          }
          columns={tableColumns}
          rowKey={key}
          rowMark={(r) => {
            const m = deletedRowMark(r);
            return isFuture(r) ? { ...m, className: "table-row--future", title: m?.title ?? t("This time lies in the future") } : m;
          }}
          selectedKey={selected}
          onSelect={(r) => {
            setSelected(key(r));
            setShowRecord(true);
            setCollapsed(false);
            // The open record goes into the address (decision R9).
            setUrlRecord(r.recordKey || null);
            noteRecordOpened();
          }}
          sort={sort}
          onSort={setSort}
          filters={filters}
          onFilter={(k, v) => setFilters((f) => ({ ...f, [k]: v }))}
          showFilters={showFilters}
          onNeedMore={loadMore}
          wrapClassName="workspace-table"
        />
      </div>
    </>
  );

  return (
    <>
      <ViewerLayout
        variant="viewer"
        layoutClassName="viewer-layout--timeline"
        width={800}
        stackScope="timeline"
        defaultStacked
        stackedViewerFirst
        main={main}
        collapsed={collapsed}
        onCollapsed={setCollapsed}
        viewer={
          showRecord && selectedRow ? (
            <RecordSide
              id={selectedRow.id}
              onBack={() => (setShowRecord(false), setUrlRecord(null))}
              onCollapse={() => (setCollapsed(true), setUrlRecord(null))}
            />
          ) : (
            <LanesViewer range={range} rangeCount={range && !loading && !Object.values(filters).some((v) => v.trim()) ? total : null} onRange={setRange} onCollapse={() => setCollapsed(true)} saved={lanesState} />
          )
        }
      />
    </>
  );
}
