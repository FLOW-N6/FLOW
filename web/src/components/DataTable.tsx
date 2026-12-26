import { Busy } from "./Busy";
import { Hl } from "./Highlight";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { CommentIcon, TagIcon } from "../icons";
import { t, tn } from "../i18n";
import { formatCount, formatTime, localRange, zoneName } from "../format";
import { Popover } from "./Annotations";
import { useVirtualScroll } from "./virtualScroll";

export type TableColumn<R> = {
  key: string;
  label: string;
  /** Tooltip addition of the header (e.g. the stored field name behind a readable label). */
  hint?: string;
  width: number;
  kind?: "timestamp" | "primary" | "text" | "compact" | "path";
  className?: string;
  value: (row: R) => string;
  render?: (row: R) => ReactNode;
  filterPlaceholder?: string;
  /** Display only: neither sortable nor filterable (e.g. list hits). */
  display?: boolean;
  /** Filterable but not sortable (column "Content": its stored form is the raw record, not the
   *  shown summary; decision R2). */
  noSort?: boolean;
  /** Column filter other than free text: a yes/no choice (boolean fields) or a number range. Time
   *  columns get a date range; columns with few values a choice (see `filterValues`). */
  filter?: "yesno" | "number";
  /** Label of a stored value in the choice of the column filter (codes in words). */
  valueLabel?: (value: string) => string;
};

/** Values of a column with counts, for a column filter that offers a choice. */
export type FilterValues = Array<{ value: string; count: number }>;

export type Sort = { key: string; dir: "asc" | "desc" } | null;

/**
 * Rows of a windowed list (spreadsheet-like): the scrollbar stands for `count` rows, only the
 * rows in view are in memory. `at` gives undefined for a row whose page is not loaded yet (a
 * placeholder is drawn); `setRange` tells which rows are in view.
 */
export type RowSource<R> = {
  count: number;
  at(index: number): R | undefined;
  /** Position of the loaded row with this key, -1 if it is not loaded. */
  indexOfKey(key: string): number;
  setRange(first: number, last: number): void;
  /** The row at `index`, loading it if needed (keyboard paging across pages). */
  load(index: number): Promise<R | undefined>;
};

type Props<R> = {
  /** All rows (a list loaded page by page via `onNeedMore`); ignored with `source`. */
  rows: R[];
  total: number;
  /** Windowed rows instead of `rows`: only what is in view is drawn and loaded. */
  source?: RowSource<R>;
  /** Position of the selected row when the caller knows it (a windowed row may not be loaded). */
  selectedIndex?: number | null;
  /** The selected row left the list (e.g. tagged under a tag filter): the position of the row that
   *  took its place, so that the arrow keys go on from there instead of from the top. */
  selectedGap?: number | null;
  /** Changes with every new query: the list scrolls back to the top (also needed when the previous
   *  rows stay shown while a new query loads, see `usePaged` `keepStale`). */
  scrollKey?: string;
  /** Windowed lists: a Shift range or "select all" that may cover rows not in memory; the
   *  caller loads and checks them. */
  onCheckRange?: (from: number, to: number, on: boolean) => void;
  /** All hits of the query are chosen as a whole (more than a selection holds): the header box shows it. */
  allSelected?: boolean;
  /** Go to a row ("go to position"): scrolls it to the top and selects it; `seq` changes per request. */
  jump?: { index: number; seq: number } | null;
  columns: Array<TableColumn<R>>;
  rowKey: (row: R) => string;
  rowHeight?: number;
  selectedKey: string | null;
  onSelect: (row: R, index: number) => void;
  sort: Sort;
  onSort: (sort: Sort) => void;
  filters: Record<string, string>;
  onFilter: (key: string, value: string) => void;
  showFilters: boolean;
  /** Per column key: its values in the selection, when there are few enough to offer as a choice. */
  filterValues?: Record<string, FilterValues | null | undefined>;
  selectable?: boolean;
  checked?: { has(key: string): boolean; readonly size: number };
  /** `rows`: the rows of `keys` (same order). */
  onCheck?: (keys: string[], on: boolean, rows: R[]) => void;
  annotations?: {
    tagCount: (row: R) => number;
    commentCount: (row: R) => number;
    onTag: (row: R, anchor: HTMLElement) => void;
    /** One column for both (ADR 0046): the tag symbol also marks attached comments; the tag popover
     *  leads to them. The filter in the header covers tags and comments. */
    onAnnotationFilter?: (anchor: HTMLElement) => void;
    /** Tags of the row, shown as small marks at the end of the first text column. */
    tags?: (row: R) => Array<{ name: string; color: string }>;
  };
  onNeedMore?: () => void;
  /** Double click or Enter on a row (e.g. open a folder). */
  onActivate?: (row: R, index: number) => void;
  /** Right click on a row (context menu). */
  onRowContextMenu?: (row: R, e: MouseEvent) => void;
  /** Additional class and tooltip per row (e.g. deleted records). */
  rowMark?: (row: R) => { className?: string; title: string; deleted?: boolean } | null;
  tableClassName?: string;
  wrapClassName?: string;
  empty?: ReactNode;
  /** Shown over the empty rows of a query without a hit; unlike `empty` it stays in the middle
   *  of the visible part when the columns are wider than the view. */
  noHits?: ReactNode;
  /** A query is running: spinner over the table (after a short delay), no empty text. */
  loading?: boolean;
};

const OVERSCAN = 12;
/** Width of the tag column: just the tag button. Same value as `.data-table__annotation-col` in studio.css. */
const TAG_COLUMN_WIDTH = 24;

const TIME = /^(\d{2}\.\d{2}\.\d{4}) (\d{2}:\d{2}:\d{2}) (.+)$/;

/** Point in time: date and time set apart; "UTC" stands once in the column header, other zones
 *  (they change with daylight saving time) stay in the row. */
function TimeCell({ value }: { value: string }) {
  const m = TIME.exec(value);
  if (!m) return <>{value}</>;
  return (
    <>
      <span className="time-cell__date">{m[1]}</span> <span className="time-cell__time">{m[2]}</span>
      {m[3] !== "UTC" ? <span className="time-cell__zone"> {m[3]}</span> : null}
    </>
  );
}

/** Path: when it does not fit, the folder is cut off at the front and the file name stays readable. */
function PathCell({ value }: { value: string }) {
  const cut = value.lastIndexOf("/") + 1;
  return (
    <span className="path-cell">
      <bdi>
        {cut ? (
          <span className="path-cell__dir">
            <Hl text={value.slice(0, cut)} cell />
          </span>
        ) : null}
        <span className="path-cell__name">
          <Hl text={value.slice(cut)} cell />
        </span>
      </bdi>
    </span>
  );
}
/** The drawn window is only moved after a shift of this many rows (< OVERSCAN). */
const SCROLL_STEP_ROWS = 4;
/** `padding-bottom` of `.data-table__viewport` (room for the horizontal scrollbar). */
const BOTTOM_PAD = 28;
/** Class of a row whose page is not loaded yet. */
const PLACEHOLDER = "data-table__row--placeholder";

export function DataTable<R>(props: Props<R>) {
  const {
    rows, columns, rowKey, selectedKey, onSelect, sort, onSort, filters, onFilter, showFilters, filterValues,
    selectable = false, checked, onCheck, annotations, onNeedMore, rowMark, tableClassName, wrapClassName, empty, noHits, onRowContextMenu, loading = false,
    source, onCheckRange, allSelected = false
  } = props;
  // One access path for both kinds of lists.
  const count = source ? source.count : rows.length;
  const rowAt = (i: number): R | undefined => (source ? source.at(i) : rows[i]);
  const indexOfKey = (key: string) => (source ? source.indexOfKey(key) : rows.findIndex((r) => rowKey(r) === key));
  const selectedAt = () => (props.selectedIndex !== undefined && props.selectedIndex !== null ? props.selectedIndex : selectedKey === null ? -1 : indexOfKey(selectedKey));
  // The row height follows from density and design (padding and font are in the CSS) and is
  // therefore measured on the rendered rows; `rowHeight` or 24 only applies until the first row exists.
  // With a fixed value the absolutely positioned rows would overlap at «Comfortable» and «Compact».
  const [measured, setMeasured] = useState<number | null>(null);
  const rowHeight = measured ?? props.rowHeight ?? 24;
  const body = useRef<HTMLTableSectionElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const track = useRef<HTMLDivElement>(null);
  /** Where the selected row of a list without `source` last stood (see `selectedGap`). */
  const lastSelected = useRef<{ key: string; index: number } | null>(null);
  useEffect(() => {
    if (source) return;
    if (selectedKey === null || !rows.length) {
      lastSelected.current = null;
      return;
    }
    const index = rows.findIndex((r) => rowKey(r) === selectedKey);
    if (index >= 0) lastSelected.current = { key: selectedKey, index };
    else if (lastSelected.current?.key !== selectedKey) lastSelected.current = null;
  }, [source, rows, selectedKey]);
  /** Height of the sticky header: scrollable besides the rows. */
  const [headHeight, setHeadHeight] = useState(64);
  const vs = useVirtualScroll(viewport, count * rowHeight, rowHeight * SCROLL_STEP_ROWS, props.scrollKey, headHeight + BOTTOM_PAD);
  const height = vs.height;
  const [widths, setWidths] = useState<Record<string, number>>({});
  const [xbar, setXbar] = useState({ thumb: 0, left: 0, scrollable: false });
  const lastAnchor = useRef<number | null>(null);

  const widthOf = (c: TableColumn<R>) => widths[c.key] ?? c.width;
  const fixed = (selectable ? 32 : 0) + (annotations ? TAG_COLUMN_WIDTH : 0);
  const tableWidth = columns.reduce((sum, c) => sum + widthOf(c), 0) + fixed;

  const updateXbar = useCallback(() => {
    const vp = viewport.current;
    const tr = track.current;
    if (!vp || !tr) return;
    const trackWidth = tr.clientWidth;
    const ratio = vp.clientWidth / Math.max(vp.scrollWidth, 1);
    const thumb = Math.max(42, trackWidth * Math.min(1, ratio));
    const maxLeft = trackWidth - thumb;
    const maxScroll = vp.scrollWidth - vp.clientWidth;
    const left = maxScroll > 0 ? (vp.scrollLeft / maxScroll) * maxLeft : 0;
    const scrollable = maxScroll > 1;
    setXbar((prev) => prev.thumb === thumb && prev.left === left && prev.scrollable === scrollable ? prev : { thumb, left, scrollable });
  }, []);

  useLayoutEffect(() => {
    const vp = viewport.current;
    if (!vp) return;
    const ro = new ResizeObserver(() => updateXbar());
    ro.observe(vp);
    return () => ro.disconnect();
  }, [updateXbar]);

  useEffect(updateXbar, [tableWidth, updateXbar]);

  useEffect(() => {
    const vp = viewport.current;
    if (!vp) return;
    // overflow-x:hidden hides the native bar; horizontal wheel movements
    // must therefore be applied manually. Line/page deltas are not pixels.
    const wheel = (e: WheelEvent) => {
      const dx = e.shiftKey && e.deltaX === 0 ? e.deltaY : e.deltaX;
      if (!dx) return;
      const unit = e.deltaMode === WheelEvent.DOM_DELTA_LINE ? rowHeight : e.deltaMode === WheelEvent.DOM_DELTA_PAGE ? vp.clientWidth : 1;
      const before = vp.scrollLeft;
      vp.scrollLeft += dx * unit;
      if (vp.scrollLeft !== before) e.preventDefault();
    };
    vp.addEventListener("wheel", wheel, { passive: false });
    return () => vp.removeEventListener("wheel", wheel);
  }, [rowHeight]);

  const measure = useCallback(() => {
    let h = 0;
    // Placeholder rows (not loaded yet) do not count: their height is not the real one.
    for (const tr of Array.from(body.current?.children ?? []).filter((x) => !x.classList.contains(PLACEHOLDER)).slice(0, 8)) h = Math.max(h, tr.getBoundingClientRect().height);
    if (h >= 1) setMeasured(Math.ceil(h - 0.01));
    const head = viewport.current?.querySelector("thead")?.getBoundingClientRect().height;
    if (head) setHeadHeight(Math.ceil(head));
  }, []);
  const first = Math.max(0, Math.floor(vs.vtop / rowHeight) - OVERSCAN);
  const last = Math.min(count, Math.ceil((vs.vtop + height) / rowHeight) + OVERSCAN);
  const anyLoaded = count > 0 && rowAt(Math.min(first + OVERSCAN, count - 1)) !== undefined;
  // Do not measure on every render (scrolling!): that forces a layout. The row height only changes
  // with the first content, the columns, the filter row or density/design/font (below).
  // By the column keys, not the array: the views build `columns` anew on every render, and a forced
  // layout on every selection or arrow-key step cost more than the rest of the render.
  const columnKeys = columns.map((c) => c.key).join("\n");
  useLayoutEffect(measure, [measure, anyLoaded, columnKeys, showFilters]);
  useEffect(() => {
    // Density, design and late-loaded fonts change the height without the table re-rendering.
    const mo = new MutationObserver(measure);
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-density", "data-design"] });
    let alive = true;
    void document.fonts?.ready.then(() => alive && measure());
    return () => {
      alive = false;
      mo.disconnect();
    };
  }, [measure]);

  useEffect(() => {
    if (!onNeedMore || source) return;
    if (rows.length < props.total && (vs.vtop + height) / rowHeight > rows.length - 40) onNeedMore();
  }, [vs.vtop, height, rows.length, props.total, rowHeight, onNeedMore]);
  // Windowed list: tell which rows are in view (it loads their pages).
  useEffect(() => source?.setRange(first, last), [source, first, last]);

  /** Scroll row `index` into view (below the sticky header, above the horizontal scrollbar). */
  const reveal = (index: number, toTop = false) => {
    const vp = viewport.current;
    if (!vp || index < 0) return;
    const top = index * rowHeight;
    if (toTop) return vs.scrollTo(top);
    // The sticky table header covers as much of the visible area as it is tall
    // (varies with the filter row and density).
    // At the bottom the horizontal scrollbar lies over the padding of the area.
    const head = (vp.querySelector("thead")?.getBoundingClientRect().height ?? 64) + (parseFloat(getComputedStyle(vp).paddingBottom) || 0);
    const now = vs.now();
    if (top < now) vs.scrollTo(top);
    else if (top + rowHeight > now + vp.clientHeight - head) vs.scrollTo(top + rowHeight - vp.clientHeight + head);
  };
  /** Row chosen by key or click whose page is still loading: the next key press continues from it. */
  const pending = useRef<number | null>(null);
  /** Select row `index`; in a windowed list it may first have to be loaded. */
  const go = (index: number) => {
    const r = rowAt(index);
    if (r !== undefined) {
      pending.current = null;
      onSelect(r, index);
      return;
    }
    if (!source) return;
    pending.current = index;
    reveal(index);
    void source.load(index).then((row) => {
      if (row !== undefined && pending.current === index) {
        pending.current = null;
        onSelect(row, index);
      }
    });
  };
  // Go to a row on request ("go to position").
  useEffect(() => {
    const j = props.jump;
    if (!j || j.index < 0 || j.index >= count) return;
    reveal(j.index, true);
    go(j.index);
  }, [props.jump?.seq]);

  // Bring the selected row into view (keyboard, paging in the viewer) – once per
  // selection: `rows` and `rowKey` also change on loading more and on every render of the view;
  // without the lock the table would jump back to the selected row on every scroll.
  const revealed = useRef<string | null>(null);
  useEffect(() => {
    if (selectedKey === null) revealed.current = null;
    if (!viewport.current || selectedKey === null || revealed.current === selectedKey) return;
    const index = selectedAt();
    if (index < 0) return;
    revealed.current = selectedKey;
    reveal(index);
  }, [selectedKey, props.selectedIndex, rows, rowKey, rowHeight, source]);

  const startResize = (col: TableColumn<R>, e: PointerEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const x0 = e.clientX;
    const w0 = widthOf(col);
    const move = (ev: PointerEvent) => setWidths((w) => ({ ...w, [col.key]: Math.max(60, w0 + ev.clientX - x0) }));
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  const dragThumb = (e: PointerEvent) => {
    const vp = viewport.current;
    const tr = track.current;
    if (!vp || !tr || !xbar.scrollable) return;
    e.preventDefault();
    const x0 = e.clientX;
    const s0 = vp.scrollLeft;
    const factor = (vp.scrollWidth - vp.clientWidth) / Math.max(1, tr.clientWidth - xbar.thumb);
    const move = (ev: PointerEvent) => {
      vp.scrollLeft = s0 + (ev.clientX - x0) * factor;
      updateXbar();
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  const onKey = (e: KeyboardEvent) => {
    // Space checks/unchecks the selected row: the row checkboxes are no tab stops (one tab stop
    // for the whole table, arrows move the selection), so the keyboard needs its own way.
    if (e.key === " " && selectable && onCheck && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const tag = (e.target as HTMLElement).tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || tag === "BUTTON") return;
      const index = selectedAt();
      const row = index >= 0 ? rowAt(index) : undefined;
      if (row !== undefined) {
        e.preventDefault();
        const key = rowKey(row);
        onCheck([key], !checked?.has(key), [row]);
        lastAnchor.current = index;
      }
      return;
    }
    if (e.key === "Enter" && props.onActivate && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const tag = (e.target as HTMLElement).tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || tag === "BUTTON") return;
      const index = selectedAt();
      const row = index >= 0 ? rowAt(index) : undefined;
      if (row !== undefined) {
        e.preventDefault();
        props.onActivate(row, index);
      }
      return;
    }
    const page = Math.max(1, Math.floor(height / rowHeight) - 1);
    const step: Record<string, number> = { ArrowDown: 1, ArrowUp: -1, PageDown: page, PageUp: -page, Home: -Infinity, End: Infinity };
    const by = step[e.key];
    if (by === undefined || e.ctrlKey || e.metaKey || e.altKey) return;
    const tag = (e.target as HTMLElement).tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    e.preventDefault();
    const index = pending.current ?? selectedAt();
    // The selected row is gone: down is the row now in its place, up the one before it.
    const gap = index >= 0 ? null : source ? (props.selectedGap ?? null) : (lastSelected.current?.index ?? null);
    const next = Math.min(count - 1, Math.max(0, gap === null ? index + by : by > 0 ? gap + by - 1 : gap + by));
    if (next >= 0) go(next);
  };

  const sortIndicator = (key: string) => (sort?.key === key ? (sort.dir === "asc" ? "↑" : "↓") : "↕");
  const nextSort = (key: string): Sort =>
    sort?.key !== key ? { key, dir: key === "ts" || key === "lastActivity" ? "desc" : "asc" } : { key, dir: sort.dir === "asc" ? "desc" : "asc" };

  // Every time column names the display zone in its header (UTC or the chosen IANA zone).
  const zone = zoneName();
  // Tag marks go to the first plain text column (the content).
  const tagColumn = annotations?.tags ? columns.find((c) => c.kind === "text")?.key : undefined;
  const cellClass = (c: TableColumn<R>) =>
    [c.kind ? `table-cell--${c.kind}` : "", c.className ?? ""].filter(Boolean).join(" ") || undefined;
  const style = (c: TableColumn<R>) => ({ width: widthOf(c), minWidth: widthOf(c) });

  // Windowed: all rows are checked when as many are checked and the ones in view are among them.
  const allChecked = useMemo(() => {
    if (!selectable || !count || !checked) return false;
    if (!source) return rows.every((r) => checked.has(rowKey(r)));
    if (checked.size < count) return false;
    for (let i = first; i < last; i++) {
      const r = source.at(i);
      if (r !== undefined && !checked.has(rowKey(r))) return false;
    }
    return true;
  }, [selectable, rows, checked, rowKey, source, count, first, last]);
  /** Check rows a..b (positions): loaded lists directly, windowed ones through the caller. */
  const checkRange = (a: number, b: number, on: boolean) => {
    if (source) {
      onCheckRange?.(a, b, on);
      return;
    }
    const slice = rows.slice(a, b + 1);
    onCheck?.(slice.map(rowKey), on, slice);
  };

  // Latest handlers and rows for the memoized rows: a row only redraws when its own content changes
  // (selection, check, tags, columns), not on every click elsewhere in the table.
  const live = useRef<RowLive<R>>(null as unknown as RowLive<R>);
  live.current = { rowKey, onSelect, onCheck, checkRange, count, pending, onActivate: props.onActivate, onRowContextMenu, annotations, lastAnchor, selectable };

  return (
    <div className={["data-table", wrapClassName ?? "analysis-stage__table workspace-table"].join(" ")} onKeyDown={onKey}>
      <div
        className="data-table__viewport"
        ref={viewport}
        tabIndex={0}
        // The vertical window follows in useVirtualScroll (only after a few rows: the rows are
        // absolutely positioned and OVERSCAN covers the gap).
        onScroll={updateXbar}
      >
        <div className="data-table__inner">
          <table className={tableClassName} style={{ width: tableWidth, minWidth: tableWidth }}>
            <thead>
              <tr>
                {selectable ? (
                  <th className="data-table__select-col data-table__select-col--header" title={source ? t("Select all rows") : t("Select all visible")}>
                    <input
                      type="checkbox"
                      aria-label={source ? t("Select all rows") : t("Select all visible rows")}
                      checked={allChecked || allSelected}
                      onChange={(e) => {
                        const on = e.currentTarget.checked;
                        // Ticked only once the rows are: the caller may still load them or refuse
                        // (too many), and then no render would take the tick back.
                        e.currentTarget.checked = allChecked || allSelected;
                        checkRange(0, count - 1, on);
                      }}
                    />
                  </th>
                ) : null}
                {annotations ? (
                  <th className="data-table__annotation-col data-table__annotation-col--header" title={t("Tags and comments")}>
                    {annotations.onAnnotationFilter ? (
                      <button type="button" className="annotation-col-filter-btn" aria-label={t("Tag and comment filter")} title={t("Tag and comment filter")} onClick={(e) => annotations.onAnnotationFilter?.(e.currentTarget)}>
                        <TagIcon />
                      </button>
                    ) : (
                      <TagIcon />
                    )}
                  </th>
                ) : null}
                {columns.map((c) => (
                  <th
                    key={c.key}
                    className={cellClass(c)}
                    scope="col"
                    aria-sort={sort?.key === c.key ? (sort.dir === "asc" ? "ascending" : "descending") : "none"}
                    data-column={c.key}
                    style={style(c)}
                  >
                    <div className="table-header-shell">
                      {c.display || c.noSort ? (
                        <span className="table-sort-button" title={c.noSort ? `${headerTitle(c)}\n${t("Filter only: sorting by the shown content is not possible.")}` : headerTitle(c)}>
                          <span>
                            {c.label}
                            {c.kind === "timestamp" ? <small className="table-header-zone"> {zone}</small> : null}
                          </span>
                        </span>
                      ) : (
                        <button type="button" className="table-sort-button" title={headerTitle(c)} onClick={() => onSort(nextSort(c.key))}>
                          <span>
                            {c.label}
                            {c.kind === "timestamp" ? <small className="table-header-zone"> {zone}</small> : null}
                          </span>
                          <span className="table-sort-button__indicator">{sortIndicator(c.key)}</span>
                        </button>
                      )}
                      <span
                        className="table-column-resizer"
                        role="separator"
                        aria-label={t("Resize {label}", { label: c.label })}
                        onPointerDown={(e) => startResize(c, e)}
                      />
                    </div>
                  </th>
                ))}
              </tr>
              {showFilters ? (
                <tr className="table-filter-row">
                  {selectable ? <th className="data-table__select-col" /> : null}
                  {annotations ? <th className="data-table__annotation-col" /> : null}
                  {columns.map((c) => (
                    <th key={c.key} className={cellClass(c)} style={style(c)}>
                      {c.display ? null : c.kind === "timestamp" ? (
                        <DateRangeFilter value={filters[c.key] ?? ""} label={c.label} onChange={(v) => onFilter(c.key, v)} />
                      ) : c.filter === "yesno" ? (
                        <select className="table-filter-input table-filter-select" aria-label={t("Filter column “{label}”", { label: c.label })} value={filters[c.key] ?? ""} onChange={(e) => onFilter(c.key, e.currentTarget.value)}>
                          <option value="">{t("all")}</option>
                          <option value="1">{t("Yes")}</option>
                          <option value="0">{t("No")}</option>
                        </select>
                      ) : c.filter === "number" ? (
                        <NumberRangeFilter value={filters[c.key] ?? ""} label={c.label} onChange={(v) => onFilter(c.key, v)} />
                      ) : filterValues?.[c.key] || (filters[c.key] ?? "").startsWith("=[") ? (
                        <ChoiceFilter value={filters[c.key] ?? ""} values={filterValues?.[c.key] ?? []} label={c.label} valueLabel={c.valueLabel} onChange={(v) => onFilter(c.key, v)} />
                      ) : <FilterInput
                        value={filters[c.key] ?? ""}
                        placeholder={c.filterPlaceholder ?? t("Filter …")}
                        label={t("Filter column “{label}”", { label: c.label })}
                        onChange={(v) => onFilter(c.key, v)}
                      />}
                    </th>
                  ))}
                </tr>
              ) : null}
            </thead>
            <tbody ref={body} style={{ height: vs.spacer, position: "relative", display: "block" }}>
              {Array.from({ length: Math.max(0, last - first) }, (_, i) => {
                const index = first + i;
                const r = rowAt(index);
                const y = vs.place(index * rowHeight);
                if (r === undefined) {
                  // Not loaded yet (its page is on the way): an empty row of the same height. A click
                  // opens the record as soon as it is there, it must not get lost.
                  return (
                    <tr key={`\u0000${index}`} className={PLACEHOLDER} aria-busy="true" data-index={index} onClick={(e) => !e.shiftKey && !e.ctrlKey && !e.metaKey && go(index)} style={{ position: "absolute", top: 0, left: 0, width: tableWidth, height: rowHeight, transform: `translateY(${y}px)` }}>
                      {selectable ? <td className="data-table__select-col" /> : null}
                      {annotations ? <td className="data-table__annotation-col" /> : null}
                      {columns.map((c) => (
                        <td key={c.key} className={cellClass(c)} style={style(c)}>
                          <span className="data-table__placeholder-bar" />
                        </td>
                      ))}
                    </tr>
                  );
                }
                const key = rowKey(r);
                const tags = tagColumn ? annotations?.tags?.(r) : undefined;
                return (
                  <DataRow<R>
                    key={key}
                    r={r}
                    rowId={key}
                    index={index}
                    selected={key === selectedKey}
                    isChecked={selectable && (allSelected || (checked?.has(key) ?? false))}
                    mark={rowMark?.(r) ?? null}
                    tagCount={annotations ? annotations.tagCount(r) : -1}
                    commentCount={annotations ? annotations.commentCount(r) : 0}
                    tagsKey={tags?.length ? tags.map((x) => `${x.name}\u0000${x.color}`).join("\u0001") : ""}
                    columns={columns}
                    widths={widths}
                    tableWidth={tableWidth}
                    rowHeight={rowHeight}
                    y={y}
                    windowed={!!source}
                    tagColumn={tagColumn}
                    zone={zone}
                    selectable={selectable}
                    live={live}
                  />
                );
              })}
            </tbody>
          </table>
          {count === 0 && empty && !loading ? empty : null}
        </div>
      </div>
      {count === 0 && !loading ? noHits : null}
      <Busy variant="overlay" active={loading} />
      <div className="data-table__xbar">
        <div className="data-table__xtrack" ref={track} aria-label={t("Scroll table horizontally")}>
          <div
            className={xbar.scrollable ? "data-table__xthumb" : "data-table__xthumb data-table__xthumb--disabled"}
            style={{ width: xbar.thumb, transform: `translateX(${xbar.left}px)` }}
            onPointerDown={dragThumb}
          />
        </div>
      </div>
    </div>
  );
}

type RowLive<R> = {
  rowKey: (row: R) => string;
  onSelect: (row: R, index: number) => void;
  onCheck?: (keys: string[], on: boolean, rows: R[]) => void;
  /** Check rows a..b (positions), also rows of a windowed list not in memory. */
  checkRange: (a: number, b: number, on: boolean) => void;
  count: number;
  /** Keyboard target still loading (windowed list); a click replaces it. */
  pending: { current: number | null };
  onActivate?: (row: R, index: number) => void;
  onRowContextMenu?: (row: R, e: MouseEvent) => void;
  annotations?: Props<R>["annotations"];
  lastAnchor: { current: number | null };
  selectable: boolean;
};

type RowProps<R> = {
  r: R;
  rowId: string;
  index: number;
  selected: boolean;
  isChecked: boolean;
  mark: { className?: string; title: string; deleted?: boolean } | null;
  /** -1: no annotation column. */
  tagCount: number;
  commentCount: number;
  /** Tags of the row as one comparable text (names and colours). */
  tagsKey: string;
  columns: Array<TableColumn<R>>;
  widths: Record<string, number>;
  tableWidth: number;
  rowHeight: number;
  /** Position of the row inside the body (`useVirtualScroll.place`). */
  y: number;
  /** Row of a windowed list: `aria-rowindex` tells its position. */
  windowed: boolean;
  tagColumn: string | undefined;
  /** Display zone: the time texts change with it. */
  zone: string;
  selectable: boolean;
  live: { current: RowLive<R> };
};

const sameMark = (a: RowProps<unknown>["mark"], b: RowProps<unknown>["mark"]) =>
  a === b || (!!a && !!b && a.className === b.className && a.title === b.title && a.deleted === b.deleted);

/** Redraw a row only when something it shows changed; handlers read the latest state via `live`. */
function sameRow(a: RowProps<unknown>, b: RowProps<unknown>): boolean {
  return (
    a.r === b.r &&
    a.rowId === b.rowId &&
    a.index === b.index &&
    a.selected === b.selected &&
    a.isChecked === b.isChecked &&
    sameMark(a.mark, b.mark) &&
    a.tagCount === b.tagCount &&
    a.commentCount === b.commentCount &&
    a.tagsKey === b.tagsKey &&
    a.columns === b.columns &&
    a.widths === b.widths &&
    a.tableWidth === b.tableWidth &&
    a.rowHeight === b.rowHeight &&
    a.y === b.y &&
    a.windowed === b.windowed &&
    a.tagColumn === b.tagColumn &&
    a.zone === b.zone &&
    a.selectable === b.selectable
  );
}

const DataRow = memo(function DataRow<R>(p: RowProps<R>) {
  const { r, rowId: key, index, selected, isChecked, mark, columns, widths, tableWidth, y, tagColumn, selectable, live } = p;
  const annotations = live.current.annotations;
  const widthOf = (c: TableColumn<R>) => widths[c.key] ?? c.width;
  const cellClass = (c: TableColumn<R>) => [c.kind ? `table-cell--${c.kind}` : "", c.className ?? ""].filter(Boolean).join(" ") || undefined;
  const style = (c: TableColumn<R>) => ({ width: widthOf(c), minWidth: widthOf(c) });
  const cls = [selected ? "is-selected" : "", isChecked ? "is-checked" : "", p.tagCount >= 0 ? "data-table__row--annotatable" : "", mark?.className ?? ""].filter(Boolean).join(" ");
  return (
    <tr
      className={cls || undefined}
      title={mark?.title}
      data-deleted={mark?.deleted ? "true" : undefined}
      data-row-id={key}
      data-index={index}
      aria-selected={selected}
      aria-rowindex={p.windowed ? index + 1 : undefined}
      style={{ position: "absolute", top: 0, left: 0, width: tableWidth, transform: `translateY(${y}px)` }}
      // Shift-click selects a range: without this the browser marks the text in between.
      onMouseDown={(e) => selectable && live.current.onCheck && e.shiftKey && e.preventDefault()}
      onClick={(e) => {
        const l = live.current;
        // Multiple selection without hitting the checkbox: Ctrl/Cmd-click toggles the
        // row, Shift-click selects from the row clicked last up to this one.
        // Shift first: Ctrl+Shift-click is a range too, as in file managers.
        if (l.selectable && l.onCheck && e.shiftKey) {
          const from = Math.min(l.lastAnchor.current ?? index, l.count - 1);
          l.checkRange(Math.min(from, index), Math.max(from, index), true);
          return;
        }
        if (l.selectable && l.onCheck && (e.ctrlKey || e.metaKey)) {
          l.onCheck([key], !isChecked, [r]);
          l.lastAnchor.current = index;
          return;
        }
        l.lastAnchor.current = index;
        l.pending.current = null;
        l.onSelect(r, index);
      }}
      onDblClick={() => live.current.onActivate?.(r, index)}
      onContextMenu={(e) => {
        const l = live.current;
        if (!l.onRowContextMenu) return;
        e.preventDefault();
        l.onSelect(r, index);
        l.onRowContextMenu(r, e as unknown as MouseEvent);
      }}
    >
      {selectable ? (
        <td className="data-table__select-col" onClick={(e) => e.stopPropagation()}>
          <input
            type="checkbox"
            // No tab stop per row (two per row made the rest of the page unreachable by Tab):
            // the table is one tab stop, Space checks the selected row.
            tabIndex={-1}
            aria-label={t("Select row {n} (Shift-click for range)", { n: index + 1 })}
            checked={isChecked}
            // Click instead of change: only the click event carries `shiftKey` (space also triggers click).
            onClick={(e) => {
              const l = live.current;
              if (e.shiftKey && l.lastAnchor.current !== null) {
                const a = Math.min(l.lastAnchor.current, l.count - 1);
                l.checkRange(Math.min(a, index), Math.max(a, index), e.currentTarget.checked);
              } else {
                l.onCheck?.([key], e.currentTarget.checked, [r]);
              }
              l.lastAnchor.current = index;
            }}
          />
        </td>
      ) : null}
      {p.tagCount >= 0 ? (
        <td className="data-table__annotation-col">
          <AnnotationTrigger kind="tag" count={p.tagCount} comments={p.commentCount} tabIndex={-1} onClick={(el) => live.current.annotations?.onTag(r, el)} />
        </td>
      ) : null}
      {columns.map((c) => {
        const value = c.value(r);
        const rowTags = c.key === tagColumn ? annotations?.tags?.(r) : undefined;
        const content = c.render ? c.render(r) : c.kind === "timestamp" ? <TimeCell value={value} /> : c.kind === "path" ? <PathCell value={value} /> : <Hl text={value} cell />;
        return (
          <td key={c.key} className={cellClass(c)} data-column={c.key} style={style(c)} title={value || undefined}>
            {rowTags?.length ? (
              <span className="data-table__tagged">
                <span className="data-table__tagged-text">{content}</span>
                {rowTags.map((tag) => (
                  <span key={tag.name} className="row-tag" style={{ "--tag": tag.color } as CSSProperties}>
                    {tag.name}
                  </span>
                ))}
              </span>
            ) : c.render ? (
              <div className="data-table__cell-inner">{content}</div>
            ) : (
              content
            )}
          </td>
        );
      })}
    </tr>
  );
}, sameRow as (a: object, b: object) => boolean) as <R>(p: RowProps<R> & { key?: string }) => ReactNode;

/**
 * Date range of a time column: from and to (DD.MM.YYYY, also MM.YYYY or YYYY). One bound alone
 * is enough. The value handed on is the text form the date filter reads ("a - b").
 */
function DateRangeFilter({ value, label, onChange }: { value: string; label: string; onChange: (v: string) => void }) {
  // An exact instant set from another view ("Open in data": `@from..to` in milliseconds) has no
  // date form: it is shown as the time and stays as it is until cleared.
  const exact = /^@(-?\d+)\.\.(-?\d+)$/.exec(value);
  if (exact) {
    const at = formatTime(Number(exact[1]));
    return (
      <span className="table-filter-range">
        <input className="table-filter-input" readOnly aria-label={label} title={at} value={at} onKeyDown={(e) => e.key === "Escape" && onChange("")} />
        <button type="button" className="table-filter-input" aria-label={t("Clear period")} title={t("Clear period")} onClick={() => onChange("")}>
          ×
        </button>
      </span>
    );
  }
  return <DateRangeInputs value={value} label={label} onChange={onChange} />;
}

function DateRangeInputs({ value, label, onChange }: { value: string; label: string; onChange: (v: string) => void }) {
  const split = (v: string): [string, string] => {
    const parts = v.split(/\s+[-–]\s+/);
    if (parts.length !== 2) return [v, ""];
    return [parts[0] === OPEN_FROM ? "" : parts[0], parts[1] === OPEN_TO ? "" : parts[1]];
  };
  const [[from, to], setDraft] = useState(() => split(value));
  useEffect(() => setDraft(split(value)), [value]);
  // A bound that is not a date (or a day that does not exist, 31.02.) is marked and nothing is
  // sent: the list must not look filtered while the server ignores the text.
  const ok = (s: string) => !s.trim() || localRange(s) !== null;
  const valid = ok(from) && ok(to);
  const joined = !valid ? "" : from.trim() && to.trim() ? `${from.trim()} - ${to.trim()}` : from.trim() ? `${from.trim()} - ${OPEN_TO}` : to.trim() ? `${OPEN_FROM} - ${to.trim()}` : "";
  const change = useLatest(onChange);
  useEffect(() => {
    if (joined === value || !valid) return;
    const timer = window.setTimeout(() => change.current(joined), 500);
    return () => window.clearTimeout(timer);
  }, [joined, value, valid]);
  const field = (v: string, set: (s: string) => void, placeholder: string, what: string) => (
    <input
      className="table-filter-input"
      placeholder={placeholder}
      aria-label={`${label}: ${what}`}
      aria-invalid={!ok(v)}
      title={ok(v) ? `${what} (${t("DD.MM.YYYY")}) · ${t("Day in {zone}", { zone: zoneName() })}` : t("Not a valid date ({format})", { format: t("DD.MM.YYYY") })}
      value={v}
      onChange={(e) => set(e.currentTarget.value)}
      onKeyDown={(e) => e.key === "Escape" && setDraft(["", ""])}
    />
  );
  return (
    <span className="table-filter-range">
      {field(from, (s) => setDraft([s, to]), t("from"), t("from"))}
      {field(to, (s) => setDraft([from, s]), t("to"), t("to"))}
    </span>
  );
}
/** Number range of a column: from and to, inclusive; one bound alone is enough (`#a..b`). */
function NumberRangeFilter({ value, label, onChange }: { value: string; label: string; onChange: (v: string) => void }) {
  const split = (v: string): [string, string] => {
    const m = /^#(.*)\.\.(.*)$/.exec(v);
    return m ? [m[1], m[2]] : ["", ""];
  };
  const [[min, max], setDraft] = useState(() => split(value));
  useEffect(() => setDraft(split(value)), [value]);
  const num = (s: string) => s.trim().replace(/[’'\s]/g, "").replace(",", ".");
  const ok = (s: string) => s === "" || /^-?\d+(\.\d+)?$/.test(s);
  const joined = (num(min) || num(max)) && ok(num(min)) && ok(num(max)) ? `#${num(min)}..${num(max)}` : "";
  const change = useLatest(onChange);
  useEffect(() => {
    if (joined === value || (!joined && (min.trim() || max.trim()))) return;
    const timer = window.setTimeout(() => change.current(joined), 500);
    return () => window.clearTimeout(timer);
  }, [joined, value, min, max]);
  const field = (v: string, set: (s: string) => void, what: string) => (
    <input className="table-filter-input" inputMode="decimal" placeholder={what} aria-label={`${label}: ${what}`} aria-invalid={!ok(num(v))} value={v} onChange={(e) => set(e.currentTarget.value)} onKeyDown={(e) => e.key === "Escape" && setDraft(["", ""])} />
  );
  return (
    <span className="table-filter-range">
      {field(min, (s) => setDraft([s, max]), t("from"))}
      {field(max, (s) => setDraft([min, s]), t("to"))}
    </span>
  );
}

/** Choice among the values of a column (`=["a","b"]`): shown when the column has few values. */
function ChoiceFilter({ value, values, label, valueLabel, onChange }: { value: string; values: FilterValues; label: string; valueLabel?: (v: string) => string; onChange: (v: string) => void }) {
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  let chosen: string[] = [];
  try {
    const list: unknown = value.startsWith("=") ? JSON.parse(value.slice(1)) : [];
    if (Array.isArray(list)) chosen = list.filter((x): x is string => typeof x === "string");
  } catch {
    chosen = [];
  }
  // A chosen value stays in the list even when the other filters leave no record with it.
  const rows = [...values, ...chosen.filter((v) => !values.some((x) => x.value === v)).map((v) => ({ value: v, count: 0 }))];
  const name = (v: string) => (v === "" ? t("(empty)") : (valueLabel?.(v) ?? v));
  const toggle = (v: string) => {
    const next = chosen.includes(v) ? chosen.filter((x) => x !== v) : [...chosen, v];
    onChange(next.length ? `=${JSON.stringify(next)}` : "");
  };
  return (
    <>
      <button
        ref={button}
        type="button"
        className={chosen.length ? "table-filter-input table-filter-choice table-filter-choice--on" : "table-filter-input table-filter-choice"}
        aria-label={t("Filter column “{label}”", { label })}
        aria-haspopup="dialog"
        aria-expanded={anchor !== null}
        onClick={(e) => setAnchor(anchor ? null : e.currentTarget.getBoundingClientRect())}
      >
        <span>{chosen.length === 0 ? t("all") : chosen.length === 1 ? name(chosen[0]) : tn(chosen.length, "{n} chosen", "{n} chosen")}</span>
        <span aria-hidden="true">▾</span>
      </button>
      {anchor ? (
        <Popover anchor={anchor} className="table-filter-popover toolbar-panel" width={Math.max(220, Math.round(anchor.width))} label={label} role="dialog" trigger={button} onClose={() => setAnchor(null)}>
          <ul className="table-filter-values">
            {rows.map((r) => (
              <li key={r.value}>
                <label>
                  <input type="checkbox" checked={chosen.includes(r.value)} onChange={() => toggle(r.value)} />
                  <span title={r.value}>{name(r.value)}</span>
                  <em>{r.count ? formatCount(r.count) : ""}</em>
                </label>
              </li>
            ))}
          </ul>
          {chosen.length ? (
            <button type="button" className="filter-section-reset" onClick={() => onChange("")}>
              {t("Reset")}
            </button>
          ) : null}
        </Popover>
      ) : null}
    </>
  );
}

/** Ref to the latest value: a debounce timer must not restart because the parent re-rendered
 *  (the views pass a new `onChange` arrow on every render, e.g. while rows load). */
function useLatest<T>(value: T) {
  const ref = useRef(value);
  ref.current = value;
  return ref;
}

/** Open bounds of a date range, in the form the date filter reads. */
/** Tooltip of a column header: the label, and the stored name when it differs. */
function headerTitle(c: { label: string; hint?: string }): string {
  return c.hint && c.hint !== c.label ? `${c.label} (${c.hint})` : c.label;
}

/** A column filter value in words for the status line: open bounds of a range as "…". */
export function filterText(value: string): string {
  const v = value.trim();
  const num = /^#(.*)\.\.(.*)$/.exec(v);
  if (num) return `${num[1] || "…"} – ${num[2] || "…"}`;
  const parts = v.split(/\s+[-–]\s+/);
  if (parts.length === 2 && (parts[0] === OPEN_FROM || parts[1] === OPEN_TO)) return `${parts[0] === OPEN_FROM ? "…" : parts[0]} – ${parts[1] === OPEN_TO ? "…" : parts[1]}`;
  return v;
}

// Open bounds of a one-sided date range: wide enough for odd recorded times (e.g. 1601 from a zero
// Windows file time), within the four-digit years the date filter reads.
const OPEN_FROM = "1000";
const OPEN_TO = "9999";

function FilterInput({ value, placeholder, label, onChange }: { value: string; placeholder: string; label: string; onChange: (v: string) => void }) {
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);
  const change = useLatest(onChange);
  useEffect(() => {
    if (draft === value) return;
    const timer = window.setTimeout(() => change.current(draft), 350);
    return () => window.clearTimeout(timer);
  }, [draft, value]);
  return (
    <input
      className="table-filter-input"
      placeholder={placeholder}
      aria-label={label}
      value={draft}
      onChange={(e) => setDraft(e.currentTarget.value)}
      onKeyDown={(e) => {
        if (e.key === "Enter") onChange(draft);
        if (e.key === "Escape") setDraft("");
      }}
    />
  );
}

/**
 * Tag or comment button. With `comments` (tables: one column for both, ADR 0046) the tag button
 * also marks comments attached to the tags with a dot; the tag popover leads to them.
 */
export function AnnotationTrigger({ kind, count, comments, onClick, tabIndex }: { kind: "tag" | "comment"; count: number; comments?: number; onClick: (el: HTMLElement) => void; tabIndex?: number }) {
  const has = count > 0;
  const both = kind === "tag" && comments !== undefined;
  const label = both
    ? has
      ? t("Edit tags and comments")
      : t("Add tag or comment")
    : kind === "tag"
      ? has
        ? t("Edit tags")
        : t("Add tag")
      : has
        ? t("Show comments")
        : t("Add comment");
  const title = !has
    ? label
    : both && comments
      ? t("{tags}, {comments} – edit", { tags: tn(count, "{n} tag", "{n} tags"), comments: tn(comments, "{n} comment", "{n} comments") })
      : kind === "tag"
        ? tn(count, "{n} tag – edit", "{n} tags – edit")
        : tn(count, "{n} comment – view/add", "{n} comments – view/add");
  return (
    <button
      type="button"
      className={`annotation-trigger annotation-trigger--${kind}${has ? " annotation-trigger--has-content" : ""}`}
      tabIndex={tabIndex}
      title={title}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation();
        onClick(e.currentTarget);
      }}
    >
      {!has ? (
        kind === "tag" ? <TagIcon /> : <CommentIcon />
      ) : (
        <svg
          className="annotation-trigger__icon--filled"
          width="16"
          height="16"
          viewBox="0 0 24 24"
          fill="currentColor"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          {kind === "tag" ? (
            <path d="M20.59 13.41 13.42 20.58a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82z" />
          ) : (
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          )}
          <text
            className="annotation-trigger__badge"
            dominantBaseline="central"
            fontSize="13"
            stroke="none"
            textAnchor="middle"
            x={kind === "tag" ? 10.8 : 12}
            y={kind === "tag" ? 11.3 : 10.2}
          >
            {count > 9 ? "9+" : count}
          </text>
        </svg>
      )}
      {both && comments ? <span className="annotation-trigger__comment-mark" aria-hidden="true" /> : null}
    </button>
  );
}
