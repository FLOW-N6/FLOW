import { Busy, LoadError } from "../components/Busy";
import { setUrlRecord } from "../urlState";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, type ArtifactRow, type CaseMeta, type MediaRef, type Query } from "../adapter";
import { formatBytes, formatCount, formatTime } from "../format";
import { appLabel, categoryLabel, columnsFor, genericColumns, descriptionsFor, deletedRowMark, galleryFirst, groupLabel, hasGallery, hasMap, mediaKind, navKind, navQuery, isPictures, mediaFilterQuery, NO_MEDIA_FILTER, pictureColumns, PATH_COLUMN, rowTime, type Column } from "../model";
import { scopeLabel, useApp, useIsUnblurred } from "../state";
import { columnFilterQuery, prefetchDetails, useColumnValues, useHistogram } from "../hooks";
import { DataTable, filterText, type RowSource, type Sort, type TableColumn } from "../components/DataTable";
import { useVirtualScroll } from "../components/virtualScroll";
import { GoToRow } from "../components/GoToRow";
import { useVirtualRows, VIRTUAL_PAGE, type VirtualRows } from "../virtualRows";
import { SeedBadge } from "../components/RecordViewer";
import { chatThreadKey, ListRecordViewer } from "./ChatsView";
import { ListHitChips, useListColumn } from "../components/ListHits";
import { Sparkline, type Range } from "../components/Sparkline";
import { Breadcrumb, ColumnMenu, ExportMenu, FilterToggle, MoreMenu, TableStatus, WorkspaceToolbar, type MenuEntry } from "../components/Toolbar";
import { ViewerLayout } from "../components/ViewerLayout";
import { TagFilterControl, CommentFilterControl, mediaFilterTexts } from "../components/FilterPanel";
import { NoHits } from "../components/NoHits";
import { listPosition } from "../listPosition";
import { Popover, recordTarget, tagLabel } from "../components/Annotations";
import { QueryTagDialog, canTagQuery } from "../components/QueryTag";
import { CommentIcon, Icon, TableCollapseIcon, TagIcon } from "../icons";
import { MapPanel } from "../components/MapPanel";
import { MediaThumb, PlayButton, useBlurMenuEntry } from "../components/Media";
import { mediaFileName } from "../components/viewers/media-kind";
import { t, tn } from "../i18n";
import { kindColumns, kindNote, quietColumns } from "../present";

/** Rows the CSV export of the server delivers at most (`CSV_MAX_ROWS` in api/csv.rs). */
const CSV_MAX_ROWS = 500_000;

/** List of audio files: play, name, format, size (copies, time and path follow as usual). */
function audioColumns(meta: CaseMeta): Column[] {
  const primary = (r: ArtifactRow) => meta.descriptions.find((d) => d.id === r.descriptionId)?.primaryTime;
  const audio = (r: ArtifactRow) => r.media.find((m) => mediaKind(m.mime) === "audio") ?? r.media[0];
  const name = (r: ArtifactRow) => {
    const m = audio(r);
    return (m && mediaFileName(m)) || r.path.split("/").pop() || "";
  };
  return [
    { key: "p.play", label: "▶", width: 46, display: true, value: () => "", render: (r) => <PlayButton m={audio(r)} /> },
    { key: "p.name", csv: "p.audioName", label: t("Name"), width: 340, kind: "primary", display: true, value: name },
    { key: "p.format", csv: "p.audioFormat", label: t("Format"), width: 90, display: true, value: (r) => (/\.([a-z0-9]{1,5})$/i.exec(name(r))?.[1] ?? "").toUpperCase() },
    { key: "p.size", csv: "p.audioSize", label: t("Size"), width: 100, className: "table-cell--num", display: true, value: (r) => formatBytes(audio(r)?.size ?? null) },
    { key: "ts", label: t("Time"), width: 172, kind: "timestamp", date: true, value: (r) => rowTime(r, r.ts, primary(r)) },
    PATH_COLUMN
  ];
}

/** Folders of programs and of the system: files there are no documents of the user — shown dimmed. */
const SYSTEM_PATH = /(^|\/)(Windows|Program Files( \(x86\))?|ProgramData|WindowsApps|\$GetCurrent|System\/Library|usr\/(lib|share)|Library\/(Frameworks|Developer)|containers\/Bundle\/Application|PrivateFrameworks)(\/|$)/i;

/** List of documents: name first, size, when changed; the folder is the path column. */
function fileColumns(meta: CaseMeta): Column[] {
  const primary = (r: ArtifactRow) => meta.descriptions.find((d) => d.id === r.descriptionId)?.primaryTime;
  const name = (r: ArtifactRow) => (typeof r.data.name === "string" && r.data.name) || r.path.split("/").pop() || "";
  const size = (r: ArtifactRow) => (typeof r.data.size === "number" ? r.data.size : (r.media[0]?.size ?? null));
  return [
    { key: "ts", label: t("Changed"), width: 172, kind: "timestamp", date: true, value: (r) => rowTime(r, r.ts, primary(r)) },
    { key: "p.name", csv: "p.fileName", label: t("Name"), width: 360, kind: "primary", display: true, value: name, render: (r) => (SYSTEM_PATH.test(r.path) ? <span className="cell-dim">{name(r)}</span> : name(r)) },
    { key: "p.size", csv: "p.fileSize", label: t("Size"), width: 100, className: "table-cell--num", display: true, value: (r) => formatBytes(size(r)) },
    PATH_COLUMN
  ];
}

function galleryMedia(r: ArtifactRow, field: string | undefined) {
  return r.media.find((m) => m.field === field) ?? r.media[0];
}

export type StackMode = "none" | "identical" | "strict" | "normal";

/** Stack key of a medium: identical (SHA-256) or near-identical (similarity index). */
function stackKey(m: MediaRef | undefined, mode: StackMode): string | null {
  if (!m || mode === "none") return null;
  if (mode === "identical") return m.sha256;
  return (mode === "strict" ? m.stack?.strict?.key : m.stack?.normal?.key) ?? m.sha256;
}

/** Width of a filmstrip tile relative to the gallery tile size. */
const FILMSTRIP_WIDTH_FACTOR = 3.2;

/** Stills of a filmstrip tile: five, spread over the whole video. */
function stripIndices(n: number): number[] {
  if (n <= 5) return Array.from({ length: n }, (_, i) => i);
  return Array.from({ length: 5 }, (_, i) => Math.round((i * (n - 1)) / 4));
}

/** Tile of a video as a filmstrip (stills from the run); follows the blur. */
const VideoStrip = memo(function VideoStrip({ m, title }: { m: MediaRef; title: string }) {
  const isUnblurred = useIsUnblurred();
  const indices = stripIndices(m.frames?.length ?? 0);
  const [urls, setUrls] = useState<Array<string | null>>([]);
  useEffect(() => {
    let alive = true;
    const pending = indices.map((i) => api.frameUrl(m, i));
    void Promise.all(pending.map((p) => p.catch(() => null))).then((u) => alive && setUrls(u));
    return () => {
      alive = false;
      // In the HTML export, release the blob: URLs (only those that were actually delivered).
      pending.forEach((p, k) => void p.then(() => api.releaseThumb?.(m, indices[k]), () => undefined));
    };
  }, [m.sha256, indices.length]);
  return (
    <span className={isUnblurred(m) ? "media-gallery__filmstrip" : "media-gallery__filmstrip wb-blurbox--blurred"} role="group" aria-label={t("{title} filmstrip", { title })}>
      {indices.map((frame, i) =>
        urls[i] ? (
          <img key={frame} className="media-gallery__filmstrip-frame" src={urls[i] ?? undefined} alt={t("{title} frame {n}", { title, n: frame + 1 })} decoding="async" loading="lazy" />
        ) : (
          <span key={frame} className="media-gallery__filmstrip-placeholder" aria-hidden="true" />
        )
      )}
    </span>
  );
});

/** Does the medium have a filmstrip (video with stills from the run)? */
const hasStrip = (m: MediaRef | undefined) => !!m && !m.blocked && mediaKind(m.mime) === "video" && (m.frames?.length ?? 0) > 0;

/** Stacks of one loaded page: its representatives in order, the size of their stacks within the
 *  page and, per row of the page, the position of the tile that stands for it. */
type PageStacks = { tiles: Array<{ row: ArtifactRow; pos: number }>; counts: Map<number, number>; tileOf: Int32Array };

/** Tile of the gallery: the record at list position `index` (undefined: its page is loading). */
type Tile = { index: number; row?: ArtifactRow };

/**
 * Arrangement of the tiles in rows. Without stacking every record is one tile (uniform grid over
 * the whole list). With stacking each page of the list is stacked on its own and starts a new
 * tile row: the tile rows of a page are known once it was loaded (its size is remembered after
 * it was dropped from memory), an unloaded page counts as unstacked.
 */
type GalleryLayout = {
  key: string;
  rows: number;
  tiles: (r: number) => Tile[];
  /** Tile row of list position `index` (of the tile that stands for it). */
  rowOf: (index: number) => number;
};

function galleryLayout(source: VirtualRows<ArtifactRow>, cols: number, stack: StackMode, stacksOf: (p: number) => PageStacks | null, sizes: Map<number, number>): GalleryLayout {
  const n = source.count;
  const key = `${source.queryKey}\n${stack}`;
  if (stack === "none")
    return {
      key,
      rows: Math.ceil(n / cols),
      tiles: (r) => {
        const out: Tile[] = [];
        for (let i = r * cols; i < Math.min(n, r * cols + cols); i++) out.push({ index: i, row: source.at(i) });
        return out;
      },
      rowOf: (i) => Math.floor(i / cols)
    };
  const pages = Math.ceil(n / VIRTUAL_PAGE);
  const pageLen = (p: number) => Math.min(VIRTUAL_PAGE, n - p * VIRTUAL_PAGE);
  const tilesIn = (p: number) => {
    const st = stacksOf(p);
    if (st) sizes.set(p, st.tiles.length);
    return st ? st.tiles.length : (sizes.get(p) ?? pageLen(p));
  };
  // Tile row where each page starts (one pass over the pages: cheap even for 100 000 pages).
  const start = new Float64Array(pages + 1);
  for (let p = 0; p < pages; p++) start[p + 1] = start[p] + Math.ceil(tilesIn(p) / cols);
  const pageAtRow = (r: number) => {
    let lo = 0;
    let hi = pages - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (start[mid] <= r) lo = mid;
      else hi = mid - 1;
    }
    return lo;
  };
  return {
    key,
    rows: start[pages],
    tiles: (r) => {
      const p = pageAtRow(r);
      const local = r - start[p];
      const st = stacksOf(p);
      if (st) return st.tiles.slice(local * cols, local * cols + cols).map((x) => ({ index: p * VIRTUAL_PAGE + x.pos, row: x.row }));
      const out: Tile[] = [];
      const len = sizes.get(p) ?? pageLen(p);
      for (let k = local * cols; k < Math.min(len, local * cols + cols); k++) out.push({ index: p * VIRTUAL_PAGE + Math.min(k, pageLen(p) - 1) });
      return out;
    },
    rowOf: (i) => {
      const p = Math.floor(i / VIRTUAL_PAGE);
      const st = stacksOf(p);
      const pos = st ? st.tileOf[i - p * VIRTUAL_PAGE] : i - p * VIRTUAL_PAGE;
      return start[p] + Math.floor(pos / cols);
    }
  };
}

function Gallery({ source, loading, selected, selectedIndex, onSelect, checked, onCheck, onCheckRange, field, size, stack, onContext, query, filmstrip: filmstripOn, jump, empty }: {
  /** Show videos as filmstrips when the selection contains only videos. */
  filmstrip: boolean;
  /** Query running: no "no media" text (the overlay shows the spinner). */
  loading: boolean;
  source: VirtualRows<ArtifactRow>;
  /** Shown in place of the tiles when the query has no hit. */
  empty: ReactNode;
  query: Query;
  onContext: (r: ArtifactRow, e: MouseEvent) => void;
  size: number;
  stack: StackMode;
  selected: number | null;
  /** List position of the selected record (-1: not known). */
  selectedIndex: number;
  onSelect: (r: ArtifactRow, index: number) => void;
  checked: { has(key: string): boolean };
  onCheck: (keys: string[], on: boolean, rows: ArtifactRow[]) => void;
  /** Shift range over list positions (rows of it may not be in memory). */
  onCheckRange: (from: number, to: number, on: boolean) => void;
  field: (r: ArtifactRow) => string | undefined;
  jump: { index: number; seq: number } | null;
}) {
  const ref = useRef<HTMLDivElement>(null);
  /** Tile clicked last: start of a Shift-click range (as in the table), a list position. */
  const anchor = useRef<number | null>(null);
  const [width, setWidth] = useState(1000);
  const gap = 6;
  const fieldRef = useRef(field);
  fieldRef.current = field;
  // Stacks per loaded page (computed once per page), tile counts of pages seen (kept after the
  // page was dropped, so the layout does not jump back): both per query and stack mode.
  const memo = useRef({ key: "", stacks: new WeakMap<ArtifactRow[], PageStacks>(), sizes: new Map<number, number>() });
  const stacksKey = `${source.queryKey}\n${stack}`;
  if (memo.current.key !== stacksKey) memo.current = { key: stacksKey, stacks: new WeakMap(), sizes: new Map() };
  const stacksOf = (p: number): PageStacks | null => {
    const rows = source.page(p);
    if (!rows) return null;
    let st = memo.current.stacks.get(rows);
    if (!st) {
      const first = new Map<string, number>();
      const tiles: PageStacks["tiles"] = [];
      const counts = new Map<number, number>();
      const tileOf = new Int32Array(rows.length);
      rows.forEach((r, pos) => {
        const k = stackKey(galleryMedia(r, fieldRef.current(r)), stack);
        const rep = k ? first.get(k) : undefined;
        if (rep !== undefined) {
          const id = tiles[rep].row.id;
          counts.set(id, (counts.get(id) ?? 1) + 1);
          tileOf[pos] = rep;
        } else {
          if (k) first.set(k, tiles.length);
          tileOf[pos] = tiles.length;
          tiles.push({ row: r, pos });
        }
      });
      st = { tiles, counts, tileOf };
      memo.current.stacks.set(rows, st);
    }
    return st;
  };
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setWidth(el.clientWidth - 20));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  // Video gallery: wider tiles with filmstrips as soon as the selection contains only videos
  // (judged by the rows in memory).
  const isVideo = (r: ArtifactRow) => mediaKind(galleryMedia(r, field(r))?.mime) === "video";
  const filmstrip = useMemo(() => filmstripOn && source.count > 0 && !source.some((r) => !isVideo(r)) && source.some((r) => hasStrip(galleryMedia(r, field(r)))), [filmstripOn, source.version, source.count]);
  const tile = filmstrip ? Math.round(size * FILMSTRIP_WIDTH_FACTOR) : size;
  const cols = Math.max(1, Math.floor((width + gap) / (tile + gap)));
  const cell = Math.floor((width - gap * (cols - 1)) / cols);
  const rowH = size + gap;
  const layout = useMemo(() => galleryLayout(source, cols, stack, stacksOf, memo.current.sizes), [source, cols, stack]);
  // Padding of the gallery above and below the rows (scrollable besides them).
  const vs = useVirtualScroll(ref, layout.rows * rowH, rowH, source.queryKey, 24);
  const first = Math.max(0, Math.floor(vs.vtop / rowH) - 2);
  const last = Math.min(layout.rows, Math.ceil((vs.vtop + vs.height) / rowH) + 2);
  const visible = useMemo(() => Array.from({ length: Math.max(0, last - first) }, (_, i) => ({ r: first + i, tiles: layout.tiles(first + i) })), [layout, first, last]);

  // Which list positions are in view: their pages are loaded.
  const from = visible[0]?.tiles[0]?.index ?? 0;
  const lastTiles = visible[visible.length - 1]?.tiles;
  const to = lastTiles?.length ? lastTiles[lastTiles.length - 1].index + 1 : from;
  useEffect(() => source.setRange(from, to), [source, from, to]);

  // Keep the first tile in view where it was when the layout changes (more columns, another
  // size, a page above got stacked when it arrived).
  const prev = useRef<{ layout: GalleryLayout; rowH: number } | null>(null);
  useLayoutEffect(() => {
    const before = prev.current;
    prev.current = { layout, rowH };
    if (!before || before.layout.key !== layout.key || (before.layout === layout && before.rowH === rowH)) return;
    const v = vs.now();
    const oldRow = Math.floor(v / before.rowH);
    const topIndex = before.layout.tiles(oldRow)[0]?.index;
    if (topIndex === undefined) return;
    const target = layout.rowOf(topIndex) * rowH + ((v - oldRow * before.rowH) * rowH) / before.rowH;
    if (Math.abs(target - v) > 1) vs.scrollTo(target);
  }, [layout, rowH]);

  // Stack sizes across the whole selection from the server (a page is only an excerpt).
  const [full, setFull] = useState<Map<string, number>>(new Map());
  const repKey = (r: ArtifactRow) => stackKey(galleryMedia(r, field(r)), stack);
  const wantedList = stack === "none" ? "" : [...new Set(visible.flatMap((v) => v.tiles.flatMap((x) => (x.row ? [repKey(x.row)] : [])).filter((k): k is string => !!k)))].join("\n");
  useEffect(() => setFull(new Map()), [query, stack]);
  useEffect(() => {
    if (stack === "none" || !wantedList) return;
    const missing = wantedList.split("\n").filter((k) => !full.has(k)).slice(0, 500);
    if (!missing.length) return;
    const ctl = new AbortController();
    const timer = window.setTimeout(() => {
      api
        .stackCounts(query, stack, missing, ctl.signal)
        .then((r) =>
          setFull((prev) => {
            const next = new Map(prev);
            for (const k of missing) next.set(k, r.counts[k] ?? 0);
            return next;
          })
        )
        .catch(() => undefined);
    }, 150);
    return () => {
      window.clearTimeout(timer);
      ctl.abort();
    };
  }, [wantedList, full, query, stack]);
  const stackSize = (r: ArtifactRow, index: number) => {
    const k = repKey(r);
    const server = k ? full.get(k) : undefined;
    const local = stack === "none" ? 0 : (stacksOf(Math.floor(index / VIRTUAL_PAGE))?.counts.get(r.id) ?? 0);
    const n = Math.max(server ?? 0, local);
    return n > 1 ? n : 0;
  };

  /** Scroll the tile row of list position `index` into view (or to the top). */
  const reveal = (index: number, toTop = false) => {
    const el = ref.current;
    if (!el || index < 0) return;
    // The gallery has padding above and below the rows (clientHeight includes it).
    const pad = parseFloat(getComputedStyle(el).paddingTop) || 0;
    const top = layout.rowOf(index) * rowH;
    const now = vs.now();
    if (toTop || top < now) vs.scrollTo(top);
    else if (top + size + 2 * pad > now + el.clientHeight) vs.scrollTo(top + size + 2 * pad - el.clientHeight);
  };
  // Keep the selected tile in view: paging in the viewer (‹ ›) and a narrower gallery (viewer
  // opened, fewer columns) otherwise left it off-screen. Only on selection or column change, not
  // while more rows load (the user may be scrolling away on purpose).
  useEffect(() => reveal(selectedIndex), [selected, cols]);
  // Go to a position ("go to row"): its tile row to the top, the record selected.
  useEffect(() => {
    if (!jump || jump.index < 0 || jump.index >= source.count) return;
    reveal(jump.index, true);
    void source.load(jump.index).then((r) => r && onSelect(r, jump.index));
  }, [jump?.seq]);

  return (
    <div
      ref={ref}
      className="media-gallery analysis-stage__table workspace-table"
      role="grid"
      aria-label={t("Image gallery")}
      aria-rowcount={layout.rows}
      style={{ ["--gallery-thumb-size" as string]: `${size}px`, ["--gallery-columns" as string]: cols, ["--gallery-item-gap" as string]: `${gap}px` }}
    >
      {/* Redrawn only when the first visible tile row changes (useVirtualScroll `step`); the
          window of rows has two rows of reserve. */}
      <div className="media-gallery__rows" role="rowgroup" style={{ height: vs.spacer, position: "relative" }}>
        {visible.map(({ r, tiles }) => (
          <div
            key={r}
            className="media-gallery__justified-row media-gallery__justified-row--square"
            role="row"
            aria-rowindex={r + 1}
            style={{ height: size, position: "absolute", top: 0, left: 0, width: "100%", transform: `translateY(${vs.place(r * rowH)}px)` }}
          >
            {tiles.map(({ index: at, row }) => {
              if (!row)
                return (
                  <div key={`\u0000${at}`} role="gridcell" aria-busy="true" className="media-gallery__cell media-gallery__cell--dynamic media-gallery__cell--placeholder" style={{ width: cell }}>
                    <span className="media-gallery__tile media-gallery__tile--dynamic" />
                  </div>
                );
              const key = String(row.id);
              const m = galleryMedia(row, field(row));
              const title = `${row.path}\n${t("SHA-256 source")} ${row.sourceSha256}${m ? `\n${t("SHA-256 media")} ${m.sha256}` : ""}\n${formatTime(row.ts)}`;
              const n = stackSize(row, at);
              return (
                <div
                  key={key}
                  role="gridcell"
                  data-row-id={key}
                  aria-selected={checked.has(key)}
                  className={checked.has(key) ? "media-gallery__cell media-gallery__cell--dynamic media-gallery__cell--checked" : "media-gallery__cell media-gallery__cell--dynamic"}
                  style={{ width: cell }}
                >
                  <button
                    type="button"
                    className={selected === row.id ? "media-gallery__tile media-gallery__tile--dynamic media-gallery__tile--selected" : "media-gallery__tile media-gallery__tile--dynamic"}
                    title={title}
                    aria-label={row.path}
                    aria-pressed={selected === row.id}
                    onClick={(e) => {
                      // Like the table: Ctrl/Cmd-click toggles the tile, Shift-click selects a range.
                      if (e.shiftKey) {
                        const a = Math.min(anchor.current ?? at, source.count - 1);
                        onCheckRange(Math.min(a, at), Math.max(a, at), true);
                        return;
                      }
                      if (e.ctrlKey || e.metaKey) {
                        onCheck([key], !checked.has(key), [row]);
                        anchor.current = at;
                        return;
                      }
                      anchor.current = at;
                      onSelect(row, at);
                    }}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      onSelect(row, at);
                      onContext(row, e as unknown as MouseEvent);
                    }}
                  >
                    <div className="media-gallery__thumb media-gallery__thumb--dynamic">
                      {filmstrip && m && hasStrip(m) ? <VideoStrip m={m} title={row.path} /> : <MediaThumb m={m} title={row.path} />}
                    </div>
                    {n ? (
                      <span
                        className="media-gallery__stack-count"
                        title={stack === "identical" ? t("{n} records with the same file in the selection", { n }) : t("{n} records with near-identical images in the selection – a review aid, not proof of identity", { n })}
                      >
                        {stack === "identical" ? t("{n} copies", { n }) : `≈${n}`}
                      </span>
                    ) : null}
                    {row.lists?.length ? (
                      <span className="media-gallery__lists">
                        <ListHitChips ids={row.lists} />
                      </span>
                    ) : null}
                  </button>
                  <label className="media-gallery__check" title={t("Select")}>
                    <input type="checkbox" aria-label={t("Select {path}", { path: row.path })} checked={checked.has(key)} onChange={(e) => onCheck([key], (e.target as HTMLInputElement).checked, [row])} />
                  </label>
                </div>
              );
            })}
          </div>
        ))}
      </div>
      {source.count === 0 && !loading && !source.error ? empty : null}
    </div>
  );
}

/** A checked row: the stable key for tagging and the duplicates merged behind it (ADR 0072). */
type Checked = { recordKey: string; duplicates: number };
/** Most rows a Shift range or "select all" checks at once (loaded in requests of 5000). */
const MAX_CHECK_RANGE = 50_000;
const NO_ROWS: ArtifactRow[] = [];

/** A shown list (table or gallery) by position, with range loading for the selection. */
type ListSource = RowSource<ArtifactRow> & { loadRange(from: number, to: number): Promise<ArtifactRow[] | null> };

/** The gallery list: the records as they come (stacks only change the drawing). */
function galleryRows(rv: VirtualRows<ArtifactRow>): ListSource {
  return {
    count: rv.count,
    at: rv.at,
    indexOfKey: (key) => {
      const id = Number(key);
      return rv.find((r) => r.id === id);
    },
    setRange: rv.setRange,
    load: rv.load,
    loadRange: rv.loadRange
  };
}

/**
 * The table list: the records with the opened duplicate groups below their row. Display positions
 * differ from list positions by the sizes of the groups opened above (few: a linear walk).
 * `toList`: list position of a display position (of the row itself, or of the group's row).
 */
function tableSource(rv: VirtualRows<ArtifactRow>, open: Map<number, { at: number; rows: ArtifactRow[] | null }>): ListSource & { toList(display: number): number; toDisplay(list: number): number } {
  const groups = [...open]
    .flatMap(([id, g]) => {
      if (!g.rows?.length) return [];
      if (rv.at(g.at)?.id !== id) {
        // The list changed (e.g. a row above was tagged and filtered away): the group moves with
        // its row. Remembered in place, for when the row is dropped from memory again.
        const i = rv.find((r) => r.id === id);
        if (i >= 0) g.at = i;
        // Another record stands there: the row left the list, and its group with it.
        else if (rv.at(g.at) !== undefined) return [];
      }
      return [{ at: g.at, rows: g.rows }];
    })
    .sort((a, b) => a.at - b.at);
  const extra = groups.reduce((n, g) => n + g.rows.length, 0);
  const resolve = (d: number): { list: number; child?: ArtifactRow } => {
    let shift = 0;
    for (const g of groups) {
      const parent = g.at + shift;
      if (d <= parent) break;
      if (d <= parent + g.rows.length) return { list: g.at, child: g.rows[d - parent - 1] };
      shift += g.rows.length;
    }
    return { list: d - shift };
  };
  const toDisplay = (i: number) => groups.reduce((d, g) => (g.at < i ? d + g.rows.length : d), i);
  if (!groups.length)
    return {
      ...galleryRows(rv),
      toList: (d) => d,
      toDisplay: (i) => i
    };
  return {
    count: rv.count + extra,
    at: (d) => {
      const x = resolve(d);
      return x.child ?? rv.at(x.list);
    },
    indexOfKey: (key) => {
      const id = Number(key);
      const i = rv.find((r) => r.id === id);
      if (i >= 0) return toDisplay(i);
      for (const g of groups) {
        const k = g.rows.findIndex((r) => r.id === id);
        if (k >= 0) return toDisplay(g.at) + 1 + k;
      }
      return -1;
    },
    setRange: (first, last) => rv.setRange(resolve(first).list, resolve(Math.max(first, last - 1)).list + 1),
    load: (d) => {
      const x = resolve(d);
      return x.child ? Promise.resolve(x.child) : rv.load(x.list);
    },
    loadRange: async (from, to) => {
      const a = resolve(from).list;
      const rows = await rv.loadRange(a, resolve(to).list);
      if (!rows) return null;
      return rows.flatMap((r, i) => [r, ...(groups.find((g) => g.at === a + i)?.rows ?? [])]);
    },
    toList: (d) => resolve(d).list,
    toDisplay
  };
}

/**
 * State that belongs to one selection (`key`): reset to `init()` synchronously when the key changes,
 * so the first render of a new selection already uses the start value. The setter acts on the
 * current key.
 */
function useNavState<T>(key: string, init: () => T): [T, (v: T | ((prev: T) => T)) => void] {
  const ref = useRef<{ key: string; value: T } | null>(null);
  if (ref.current === null || ref.current.key !== key) ref.current = { key, value: init() };
  const [, redraw] = useState(0);
  const set = useCallback((v: T | ((prev: T) => T)) => {
    const cur = ref.current!;
    const next = typeof v === "function" ? (v as (prev: T) => T)(cur.value) : v;
    if (Object.is(next, cur.value)) return;
    ref.current = { key: cur.key, value: next };
    redraw((n) => n + 1);
  }, []);
  return [ref.current.value, set];
}

export function RecordsView() {
  const { nav, setNav, meta, baseQuery, annotationVersion, countVersion, setAnnotating, errorsOnly, setErrorsOnly, deletedMode, setDeletedMode, dedupe, setDedupe, pendingFilter, setPendingFilter, mediaFilter, setMediaFilter, toast, tags, applyTag, setContextMenu, readOnly, noteRecordOpened } = useApp();
  const blurEntry = useBlurMenuEntry();
  const navKey = `${nav.group}/${nav.category}/${nav.app ?? ""}/${nav.description}`;
  // Sorting, column filters, period and gallery mode belong to the selection: back to their start
  // values in the same render in which the selection changes (an effect would first send the new
  // selection's requests with the old values and abort them right after).
  const [sort, setSort] = useNavState<Sort>(navKey, () => null);
  const [filters, setFilters] = useNavState<Record<string, string>>(navKey, () => ({}));
  const [showFilters, setShowFilters] = useState(false);
  const [range, setRange] = useNavState<Range>(navKey, () => null);
  const [selected, setSelected] = useState<number | null>(null);
  /** List position of the selected record and the list it belongs to: the record need not be in
   *  memory (windowed list), its neighbours are found by position. */
  const [selectedAt, setSelectedAt] = useState<{ index: number; list: string } | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  // Selection by row ID with the stable key (tagging) and the duplicates merged behind the row:
  // selected rows need not stay in memory, and a selection survives filter changes.
  const [checked, setChecked] = useState<Map<string, Checked>>(new Map());
  /** Rows of Shift ranges being loaded to be checked. */
  const [selecting, setSelecting] = useState(0);
  /** "Select all" on a list larger than a selection can hold: all hits of the query, tagged on
   *  the server (`allHitsDialog`: tagging or removing, at the button). */
  const [allHits, setAllHits] = useState(false);
  const [allHitsDialog, setAllHitsDialog] = useState<{ on: boolean; anchor: DOMRect } | null>(null);
  /** "Go to row" request; `seq` makes the same row requestable again. */
  const [jump, setJump] = useState<{ index: number; seq: number } | null>(null);
  const [hidden, setHidden] = useState<Set<string>>(new Set());
  // Audio starts as a list: its tiles would all show the same symbol.
  const startsAsTiles = () => galleryFirst(nav, meta) && navKind(nav.category) !== "audio";
  const [galleryMode, setGalleryMode] = useNavState<"thumbs" | "table">(navKey, () => (startsAsTiles() ? "thumbs" : "table"));
  const [thumbSize, setThumbSize] = useState(164);
  // Videos as filmstrips (default); applies when the gallery shows only videos.
  const [filmstrip, setFilmstrip] = useState(true);
  // Default: stack near-identical images (presentation, not a filter; without similarity index like identical).
  const [stack, setStack] = useState<StackMode>("normal");
  const [tableCollapsed, setTableCollapsed] = useState(false);
  const [annotationFilter, setAnnotationFilter] = useState<{ anchor: DOMRect } | null>(null);
  // A search across all categories lists each file once (media, recycle bin, timestamps … of the same file); can be switched off under "…".
  const [fileOnce, setFileOnce] = useState(true);

  useEffect(() => {
    setSelected(null);
    setChecked(new Map());
    setHidden(new Set());
  }, [navKey]);
  // Column filter from another view (e.g. "Records from this file"), after the reset.
  useEffect(() => {
    if (!pendingFilter) return;
    setFilters({ [pendingFilter.key]: pendingFilter.value });
    // The filter row is off by default; a filter set from outside must not act invisibly.
    setShowFilters(true);
    setPendingFilter(null);
  }, [pendingFilter, navKey]);

  const descs = descriptionsFor(nav, meta);
  const gallery = hasGallery(nav, meta);
  const isGallery = gallery && galleryMode === "thumbs";
  const isMap = hasMap(nav, meta);
  // A selection of one kind (calls, contacts, e-mail …) gets the columns of that kind.
  const kinded = useMemo(() => kindColumns(nav, meta), [nav, meta]);
  const allColumns = useMemo(() => kinded ?? quietColumns(navKind(nav.category) === "audio" ? audioColumns(meta) : isPictures(nav) ? pictureColumns() : navKind(nav.category) && nav.group === "documents" ? fileColumns(meta) : columnsFor(nav, meta), meta), [kinded, nav, meta]);
  // Stable column lists: the table redraws a row only when its columns or its own content change.
  const columns = useMemo(() => allColumns.filter((c) => !hidden.has(c.key)), [allColumns, hidden]);
  const dateKeys = useMemo(() => new Set(allColumns.filter((c) => c.date).map((c) => c.key)), [allColumns]);

  const query = useMemo(
    () => ({
      ...baseQuery,
      ...navQuery(nav, meta),
      hasMedia: isGallery ? 1 : undefined,
      // Search across all categories: each file once (media, recycle bin, timestamps … of the same
      // file). Only applies without a category; not without search text, so that "All" counts fast.
      fileOnce: baseQuery.q && fileOnce ? "1" : undefined,
      sort: sort ? `${sort.key}.${sort.dir}` : undefined,
      from: range?.from,
      to: range?.to,
      ...columnFilterQuery(filters, dateKeys),
      ...mediaFilterQuery(nav, mediaFilter)
    }),
    [baseQuery, nav, meta, sort, range, filters, dateKeys, isGallery, mediaFilter, fileOnce]
  );
  const histQuery = useMemo(() => ({ ...query, from: undefined, to: undefined, sort: undefined }), [query]);
  // Windowed: only the pages in view are in memory (millions of rows; ADR 0013 seek paging).
  // Previous rows stay briefly while a filter or the sorting changes, not when the columns change.
  const columnLayout = `${navKey}|${isGallery}|${allColumns.map((c) => c.key).join(",")}`;
  const rowsOptions = useMemo(() => ({ keepStale: true, layout: columnLayout }), [columnLayout]);
  const rv = useVirtualRows<ArtifactRow>((q, signal) => api.artifacts(q, signal), query, annotationVersion, rowsOptions);
  const loading = rv.loading;
  const stale = rv.stale;
  // Records folded away (duplicate groups, "each file once"): asked once the first page of this
  // query is there (not the previous query's rows kept meanwhile), so the extra count never delays the list.
  const [folded, setFolded] = useState<{ n: number; total: number } | null>(null);
  // Keyed on the query (not `!loading`): in the render in which the query changes, `loading` is
  // still false, which sent the request for the new query and aborted it right after.
  const firstPage = rv.loadedKey === rv.queryKey && !stale;
  useEffect(() => {
    setFolded(null);
    const q: Query = query;
    if (!firstPage || !api.folded || (q.dedupe !== "1" && q.fileOnce !== "1")) return;
    const ac = new AbortController();
    api
      .folded(query, ac.signal)
      .then((r) => setFolded(typeof r.folded === "number" && r.folded > 0 ? { n: r.folded, total: r.total ?? 0 } : null))
      .catch(() => {});
    return () => ac.abort();
  }, [query, countVersion, firstPage]);
  const hist = useHistogram(histQuery, countVersion, true);
  // Columns whose filter may become a choice: fields of the data, no time, yes/no or number columns.
  const choiceKeys = useMemo(() => columns.filter((c) => !c.display && !c.filter && c.kind !== "timestamp" && /^[dc]\./.test(c.key)).map((c) => c.key), [columns]);
  const filterValues = useColumnValues(query, choiceKeys, showFilters && !isGallery, countVersion);

  // Duplicate groups (ADR 0072): an opened row shows the other records of its group below it.
  // Keyed by row ID with the list position of the row (positions below shift by the group size).
  const [open, setOpen] = useState<Map<number, { at: number; rows: ArtifactRow[] | null }>>(new Map());
  useEffect(() => setOpen(new Map()), [query]);
  // All hits of another query are other records.
  useEffect(() => {
    setAllHits(false);
    setAllHitsDialog(null);
  }, [query]);
  const loadGroup = (id: number) =>
    api
      .duplicates(id)
      .then((d) =>
        setOpen((m) => {
          const g = m.get(id);
          return g ? new Map(m).set(id, { ...g, rows: d.rows }) : m;
        })
      )
      .catch((e: Error) => {
        toast(e.message);
        // Not shown as opened without its rows; a click tries again.
        setOpen((m) => {
          if (!m.has(id) || m.get(id)!.rows) return m;
          const n = new Map(m);
          n.delete(id);
          return n;
        });
      });
  // Tags or comments changed: reload the opened groups (their rows carry them).
  useEffect(() => {
    for (const id of open.keys()) void loadGroup(id);
  }, [annotationVersion]);
  const parentOf = useMemo(() => {
    const m = new Map<number, number>();
    for (const [id, g] of open) for (const c of g.rows ?? []) m.set(c.id, id);
    return m;
  }, [open]);
  /** Rows of the table: the list with the opened groups below their row (display positions). */
  const shown = useMemo(() => tableSource(rv, open), [rv, open]);
  const toggleGroup = (r: ArtifactRow, at: number) => {
    if (open.has(r.id)) {
      setOpen((m) => {
        const n = new Map(m);
        n.delete(r.id);
        return n;
      });
      return;
    }
    if (at < 0) return;
    setOpen((m) => new Map(m).set(r.id, { at: shown.toList(at), rows: null }));
    void loadGroup(r.id);
  };
  /** Duplicates hidden behind a row (merged and not opened): a tag applies to them too (default). */
  const hiddenDuplicates = (r: ArtifactRow) => (dedupe && !open.has(r.id) && !parentOf.has(r.id) ? (r.duplicateCount ?? 0) : 0);
  // The duplicates column appears once a loaded row has duplicates and stays for the query
  // (rows scrolled away must not make it vanish).
  const dupSeen = useRef({ list: "", on: false });
  if (dupSeen.current.list !== rv.queryKey) dupSeen.current = { list: rv.queryKey, on: false };
  if (!dupSeen.current.on && rv.some((r) => (r.duplicateCount ?? 0) > 0)) dupSeen.current.on = true;
  const hasDuplicates = dupSeen.current.on;

  // Position of the selected record in the shown list: found among the loaded rows, otherwise
  // as remembered for this list (the row may have been dropped from memory).
  const listKey = `${rv.queryKey}\n${isGallery ? "g" : "t"}`;
  const list: ListSource = isGallery ? galleryRows(rv) : shown;
  const found = selected === null ? -1 : list.indexOfKey(String(selected));
  const at = listPosition(found, selectedAt?.list === listKey ? selectedAt.index : -1, list.count, (i) => list.at(i) !== undefined);
  const index = at.index;
  // The neighbours of the selection are loaded ahead: a step with the arrow keys or ‹ › then shows
  // the next record at once. After the selected record's own request, so that one goes first.
  // Chat messages open in their conversation instead (no record detail).
  const detailId = (r: ArtifactRow | undefined) => (r && !chatThreadKey(r, meta) ? r.id : undefined);
  const prevId = at.prev >= 0 ? detailId(list.at(at.prev)) : undefined;
  const nextId = at.next >= 0 ? detailId(list.at(at.next)) : undefined;
  useEffect(() => {
    if (selected === null || isMap) return;
    const timer = window.setTimeout(() => prefetchDetails([nextId, prevId], annotationVersion), 30);
    return () => window.clearTimeout(timer);
  }, [selected, prevId, nextId, annotationVersion, isMap]);
  const select = (r: ArtifactRow | undefined, at?: number) => {
    if (!r) return;
    setSelected(r.id);
    setSelectedAt(at === undefined ? null : { index: at, list: listKey });
    setCollapsed(false);
    // The open record goes into the address (decision R9).
    setUrlRecord(r.recordKey || null);
    noteRecordOpened();
  };
  /** A record chosen on the map (G15): selected, and the list moves to it – at once when its row
   *  is loaded, otherwise at the position the server counts for it (orders by time). */
  const mapPick = useRef(0);
  const selectFromMap = (id: number) => {
    setSelected(id);
    setSelectedAt(null);
    const seq = ++mapPick.current;
    if (isGallery || shown.indexOfKey(String(id)) >= 0 || !api.position) return;
    const at = listKey;
    api
      .position(query, id)
      .then((i) => {
        if (seq === mapPick.current && i !== null && i >= 0 && i < rv.count) setSelectedAt({ index: shown.toDisplay(i), list: at });
      })
      .catch(() => undefined);
  };
  /** Select the row at a position, loading it if needed (viewer ‹ › across pages). */
  const selectAt = (at: number) => {
    const r = list.at(at);
    if (r) return select(r, at);
    void list.load(at).then((row) => row && select(row, at));
  };
  const updateChecked = (keys: string[], on: boolean, rows: ArtifactRow[]) => {
    // "All hits" is one selection on the server, it cannot leave out single rows: unticking one
    // ends it, and says why nothing is ticked any more.
    if (allHits) {
      if (on) return;
      setAllHits(false);
      setAllHitsDialog(null);
      toast(t("“All hits” cannot leave out single rows, so the selection was cleared. Narrow the hits with filters or tick the rows you need."));
      return;
    }
    setChecked((prev) => {
      const next = new Map(prev);
      keys.forEach((k, i) => {
        const r = rows[i];
        if (on && r) next.set(k, { recordKey: r.recordKey, duplicates: hiddenDuplicates(r) });
        else if (!on) next.delete(k);
      });
      return next;
    });
  };
  /** Check or uncheck list positions from..to, loading rows not in memory (requests of up to 5000 rows). */
  const checkRange = (from: number, to: number, on: boolean) => {
    if (to < from) return;
    // "Select all" beyond the limit: all hits of the query instead of a list of rows.
    // The same while the total is not counted yet: the rows known so far are not all of them.
    if (from === 0 && to === list.count - 1 && (to - from + 1 > MAX_CHECK_RANGE || rv.total < 0) && canTagQuery(readOnly)) {
      setAllHits(on);
      if (on) setChecked(new Map());
      return;
    }
    // A Shift range while all hits are chosen: as for a single row.
    if (allHits) return updateChecked([], on, []);
    if (to - from + 1 > MAX_CHECK_RANGE) {
      toast(t("At most {n} rows can be selected at once; narrow the list with filters.", { n: formatCount(MAX_CHECK_RANGE) }));
      return;
    }
    const done = (rows: ArtifactRow[]) => updateChecked(rows.map((r) => String(r.id)), on, rows);
    // Rows not in memory are loaded first (5000 take a second or two): say so meanwhile.
    setSelecting((n) => n + to - from + 1);
    void list
      .loadRange(from, to)
      .then((rows) => rows && done(rows))
      .catch((e: Error) => toast(e.message))
      .finally(() => setSelecting((n) => Math.max(0, n - (to - from + 1))));
  };

  const listColumn = useListColumn();
  const tagMarks = useMemo(() => new Map(tags.map((tag) => [tag.id, { name: tagLabel(tag.name), color: tag.color }])), [tags]);
  // Latest list and handler for the memoized column (its position in the list changes as pages load).
  const toggleRef = useRef((r: ArtifactRow) => toggleGroup(r, shown.indexOfKey(String(r.id))));
  toggleRef.current = (r: ArtifactRow) => toggleGroup(r, shown.indexOfKey(String(r.id)));
  const dupColumn = useMemo((): TableColumn<ArtifactRow> => ({
    key: "duplicates",
    label: t("Duplicates"),
    width: 84,
    display: true,
    className: "table-cell--compact",
    value: (r) => (r.duplicateCount ? String(r.duplicateCount) : ""),
    render: (r) => {
      if (parentOf.has(r.id))
        return (
          <span className="dup-child-mark" title={t("Duplicate of the row above")}>
            ↳
          </span>
        );
      const n = r.duplicateCount ?? 0;
      if (!n) return null;
      if (!dedupe)
        return (
          <span className="dup-toggle dup-toggle--static" title={tn(n + 1, "{n} record with the same content in this case", "{n} records with the same content in this case")}>
            ×{formatCount(n + 1)}
          </span>
        );
      const isOpen = open.has(r.id);
      return (
        <button
          type="button"
          className="dup-toggle"
          aria-expanded={isOpen}
          title={isOpen ? t("Hide duplicates") : tn(n, "Show {n} further record with the same content", "Show {n} further records with the same content")}
          onClick={(e) => {
            e.stopPropagation();
            toggleRef.current(r);
          }}
        >
          {isOpen ? "▾" : "▸"} +{formatCount(n)}
        </button>
      );
    }
  }), [parentOf, dedupe, open]);
  const withDuplicates = hasDuplicates || open.size > 0;
  const tableColumns = useMemo(
    (): Array<TableColumn<ArtifactRow>> => [
      ...(withDuplicates ? [dupColumn] : []),
      ...(listColumn ? [listColumn] : []),
      ...columns.map((c: Column) => ({ ...c, filterPlaceholder: c.date ? t("DD.MM.YYYY") : undefined }))
    ],
    [withDuplicates, dupColumn, listColumn, columns]
  );
  const single = nav.description ? descs[0] : undefined;
  const where =
    nav.group === "all" ? (
      <Breadcrumb trail={[{ label: t("Data") }]} current={t("All")} />
    ) : (
      <Breadcrumb
        trail={[
          { label: t("Data") },
          ...(nav.category ? [{ label: groupLabel(meta, nav.group), onClick: () => setNav({ group: nav.group, category: null, description: null }) }] : []),
          ...((nav.description || nav.app) && nav.category ? [{ label: categoryLabel(meta, nav.category), onClick: () => setNav({ group: nav.group, category: nav.category, description: null }) }] : []),
          ...(nav.description && nav.app && nav.category ? [{ label: appLabel(meta, nav.category, nav.app), onClick: () => setNav({ group: nav.group, category: nav.category, description: null, app: nav.app }) }] : [])
        ]}
        current={single ? single.title : nav.category && nav.app ? appLabel(meta, nav.category, nav.app) : nav.category ? categoryLabel(meta, nav.category) : groupLabel(meta, nav.group)}
      />
    );

  const gallerySwitch = gallery ? (
    <div className="view-segment" role="tablist" aria-label={t("Media view")}>
      {(["thumbs", "table"] as const).map((m) => (
        <button key={m} type="button" role="tab" aria-selected={galleryMode === m} className={galleryMode === m ? "view-segment__tab view-segment__tab--active" : "view-segment__tab"} onClick={() => setGalleryMode(m)}>
          <Icon name={m === "thumbs" ? "tiles" : "rows"} />
          {m === "thumbs" ? t("Thumbnails") : t("Table")}
        </button>
      ))}
    </div>
  ) : null;

  // The gallery shows only records with a medium: name it so, so the count does not look like a loss.
  // While the first page loads, "0 of 0" would read like an empty result.
  // While the total is not counted yet the list grows as pages arrive: "1,400+".
  // After a failed load the total is unknown: "–", never "0" (that would read as "nothing found").
  const totalText = rv.error ? "–" : rv.total >= 0 ? formatCount(rv.total) : `${formatCount(rv.count)}+`;
  const shownOf = loading && rv.count === 0 && !rv.error
    ? t("Loading …")
    : isGallery
    ? t("{total} objects with media", { total: totalText })
    : t("{total} objects", { total: totalText });
  // Counts, source and sorting stand in the status line under the table; the toolbar keeps path and tools.
  const sortColumn = sort ? (allColumns.find((c) => c.key === sort.key)?.label ?? sort.key) : "";
  const sortText = sort
    ? sort.dir === "asc"
      ? t("Sorted by {column}, ascending", { column: sortColumn })
      : t("Sorted by {column}, descending", { column: sortColumn })
    : t("Sorted by time, newest first");
  const foldedText = folded && !(loading && rv.count === 0) ? ` · ${tn(folded.n, "{n} further record folded", "{n} further records folded", { n: formatCount(folded.n) })}` : "";
  const foldedTitle = folded ? t("Records with the same content (duplicates) and further views of the same file (“each file once”) are folded into one row. {total} records match without folding. Switch it off under “More”.", { total: formatCount(folded.total) }) : undefined;
  // Column filters and the period keep filtering while the filter row is hidden: named in the
  // status line (with a way to clear them) and counted on the filter button.
  const activeColumnFilters = Object.entries(filters).filter(([, v]) => v.trim());
  const mediaTexts = isPictures(nav) ? mediaFilterTexts(mediaFilter) : { origin: "", place: "" };
  const filteredParts = [
    ...activeColumnFilters.map(([k, v]) => `${allColumns.find((c) => c.key === k)?.label ?? k} “${filterText(v)}”`),
    ...(range ? [t("Period {from} – {to}", { from: formatTime(range.from), to: formatTime(range.to) })] : []),
    ...(mediaTexts.origin ? [`${t("Origin")} “${mediaTexts.origin}”`] : []),
    ...(mediaTexts.place ? [mediaTexts.place] : [])
  ];
  const filteredText = filteredParts.length ? t("Filtered by: {filters}", { filters: filteredParts.join(", ") }) : undefined;
  const clearFiltered = () => {
    setFilters({});
    setRange(null);
    if (isPictures(nav)) setMediaFilter(NO_MEDIA_FILTER);
  };
  const noHits = rv.error ? null : (
    <NoHits
      title={isGallery ? t("No media for the current selection.") : undefined}
      own={[
        ...activeColumnFilters.map(([k, v]) => `${allColumns.find((c) => c.key === k)?.label ?? k} “${filterText(v)}”`),
        ...(range ? [t("Period {from} – {to}", { from: formatTime(range.from), to: formatTime(range.to) })] : [])
      ]}
      onClearOwn={() => {
        setFilters({});
        setRange(null);
      }}
    />
  );
  const status = <TableStatus filtered={filteredText} onClearFiltered={clearFiltered} shown={rv.count} total={rv.count} text={shownOf + foldedText} title={foldedTitle} selected={selecting ? t("Selecting {n} rows …", { n: formatCount(selecting) }) : checked.size ? t("{n} selected", { n: formatCount(checked.size) }) : undefined} source={[scopeLabel(meta), kindNote(nav, meta)].filter(Boolean).join(" · ")} sort={isGallery ? undefined : sortText} />;
  /** Duplicates hidden behind the selected rows (ADR 0072). */
  const checkedDuplicates = () => [...checked.values()].reduce((n, c) => n + c.duplicates, 0);
  const checkedTargets = () => [...checked.values()].map((c) => recordTarget({ recordKey: c.recordKey }));
  const tagChecked = (anchor: HTMLElement) =>
    setAnnotating({
      kind: "tag",
      targets: checkedTargets(),
      anchor: anchor.getBoundingClientRect(),
      currentTags: [],
      duplicates: checkedDuplicates()
    });
  const commentChecked = (anchor: HTMLElement) =>
    setAnnotating({
      kind: "comment",
      targets: checkedTargets(),
      anchor: anchor.getBoundingClientRect(),
      currentTags: []
    });
  /** Targets of an action: the selected records if `r` is among them, otherwise `r` alone;
   *  `duplicates`: records merged behind them (tags apply to them too). */
  const targetsFor = (r: ArtifactRow): { targets: string[]; tags: number[]; duplicates: number } => {
    if (checked.has(String(r.id)) && checked.size > 1) {
      return {
        targets: checkedTargets(),
        tags: [],
        duplicates: checkedDuplicates()
      };
    }
    return { targets: [recordTarget(r)], tags: r.tags, duplicates: hiddenDuplicates(r) };
  };
  const openMenu = (r: ArtifactRow, e: MouseEvent) => {
    const { targets, tags: current, duplicates } = targetsFor(r);
    setContextMenu({ x: e.clientX, y: e.clientY, targets, tags: current, path: r.path, sha256: r.sourceSha256, recordKey: r.recordKey, duplicates });
  };
  // Keyboard shortcuts on the selected record: 1–9 toggle tag, T tags, C comment. Layout effect: a
  // passive one runs only after the next frame, and a key pressed until then would tag the previous
  // selection.
  useLayoutEffect(() => {
    const key = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (readOnly || e.ctrlKey || e.metaKey || e.altKey) return;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable)) return;
      // Open context menu or dialog: the key belongs there, not to the record behind it.
      if (el?.closest?.('[role="menu"], [role="dialog"]')) return;
      // Only the keys handled here: every other key (arrow keys!) must not pay for the lookups
      // below, least of all for `getBoundingClientRect`, which forces a layout right after a render.
      if (!/^[1-9tTcC]$/.test(e.key)) return;
      const r = index >= 0 ? list.at(index) : undefined;
      if (!r || r.id !== selected) return;
      // Every row is ticked: a tag key means all of them, which asks first.
      if (allHits && !/^[cC]$/.test(e.key)) {
        e.preventDefault();
        setAllHitsDialog({ on: true, anchor: new DOMRect(window.innerWidth / 2, 120, 0, 0) });
        return;
      }
      const { targets, tags: current, duplicates } = targetsFor(r);
      const anchor = document.querySelector(`[data-row-id="${r.id}"]`)?.getBoundingClientRect() ?? new DOMRect(window.innerWidth / 2, 120, 0, 0);
      if (/^[1-9]$/.test(e.key)) {
        const tag = tags[Number(e.key) - 1];
        if (!tag) return;
        e.preventDefault();
        const on = !(targets.length === 1 && current.includes(tag.id));
        void applyTag(targets, tag.id, on, duplicates > 0).catch((err: Error) => toast(err.message));
      } else if (e.key === "t" || e.key === "T") {
        e.preventDefault();
        setAnnotating({ kind: "tag", targets, anchor, currentTags: current, duplicates });
      } else if (e.key === "c" || e.key === "C") {
        e.preventDefault();
        setAnnotating({ kind: "comment", targets, anchor, currentTags: [] });
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });
  // The columns of a kind are put together in the viewer; the export delivers the general ones (time, type, content, path).
  // The composed columns `p.*` of pictures, audio and files have a key of their own there (`csv`); one
  // without (the play button) is left out: an empty column would read like "nothing recorded".
  const csvColumns = () => [...(hasDuplicates ? [{ key: "duplicates", label: t("Duplicates") }] : []), ...(kinded ? genericColumns(meta) : columns).filter((c) => c.csv || !c.key.startsWith("p.")).map((c) => ({ key: c.csv ?? c.key, label: c.label }))];
  // The server's CSV export stops after `CSV_MAX_ROWS` rows (crates/flown6-view/src/api/csv.rs):
  // say so instead of handing over a silently shortened file.
  const noteLimit = () => {
    // While the total is not counted yet, the rows known so far are a lower bound.
    if (Math.max(rv.total, rv.count) > CSV_MAX_ROWS) toast(t("Export limited to {n} rows; use `flowN6 export` for all", { n: formatCount(CSV_MAX_ROWS) }));
  };
  const exportCsv = () => {
    noteLimit();
    api.downloadCsv(query, csvColumns()).catch((e: Error) => toast(e.message));
  };
  // The export follows the view; this variant lists every duplicate as its own row (ADR 0072).
  const exportAll = () => {
    noteLimit();
    api.downloadCsv({ ...query, dedupe: undefined }, csvColumns()).catch((e: Error) => toast(e.message));
  };
  // The selected rows, whatever the filters are now (rows stay selected when a filter changes);
  // the order follows the table.
  const exportChecked = () =>
    api
      .downloadCsv(
        { sort: query.sort, ids: [...checked.keys()].join(",") },
        csvColumns().filter((c) => c.key !== "duplicates")
      )
      .catch((e: Error) => toast(e.message));
  // In a file kind (Media › Video …) the tile shows the medium of that kind, not the record's first one.
  const kind = navKind(nav.category);
  // Stable between renders: the gallery's memos (stacks, filmstrip check over all loaded rows) depend on it.
  const galleryField = useMemo(() => {
    const byId = new Map(meta.descriptions.map((d) => [d.id, d.views?.gallery?.media]));
    return (r: ArtifactRow) => (kind ? r.media.find((m) => mediaKind(m.mime) === kind)?.field : undefined) ?? byId.get(r.descriptionId);
  }, [kind, meta.descriptions]);

  const main = (
    <>
      {!isGallery ? <Sparkline hist={hist} range={range} onRange={setRange} /> : null}
      <WorkspaceToolbar
        where={
          <>
            {where}
            {single ? <SeedBadge d={single} /> : null}
          </>
        }
        what={null}
      >
        {/* One switch with the other tools on the right; on the left only what filters. */}
        {gallerySwitch ? (
          <div className="toolbar__action" data-slot="view">
            {gallerySwitch}
          </div>
        ) : null}
        <div className="toolbar__action" data-slot="view">
          <GoToRow count={list.count} onGo={(i) => setJump((j) => ({ index: i, seq: (j?.seq ?? 0) + 1 }))} />
        </div>
        <FilterToggle on={showFilters} active={filteredParts.length} onToggle={() => setShowFilters(!showFilters)} />
        {isMap && !isGallery ? (
          <div className="toolbar__action" data-slot="view">
            <button type="button" className="workspace-toolbar__icon" aria-label={t("Collapse table")} title={t("Collapse table")} onClick={() => setTableCollapsed(true)}>
              <TableCollapseIcon />
            </button>
          </div>
        ) : null}
        {isGallery ? (
          <div className="toolbar__action" data-slot="view">
            <button
              type="button"
              className="workspace-toolbar__icon"
              aria-label={t("Adjust thumbnail size")}
              title={t("Thumbnail size: {size}", { size: thumbSize === 120 ? t("small") : thumbSize === 164 ? t("medium") : t("large") })}
              onClick={() => setThumbSize(thumbSize === 120 ? 164 : thumbSize === 164 ? 224 : 120)}
            >
              <Icon name="thumbSize" />
            </button>
          </div>
        ) : (
          <ColumnMenu
            columns={allColumns.map((c) => ({ key: c.key, label: c.label, visible: !hidden.has(c.key) }))}
            changed={hidden.size > 0}
            onReset={() => setHidden(new Set())}
            onToggle={(k) => {
              const next = new Set(hidden);
              if (next.has(k)) next.delete(k);
              else {
                next.add(k);
                // A hidden column does not keep filtering and sorting invisibly.
                setFilters((f) => {
                  if (!(k in f)) return f;
                  const { [k]: _gone, ...rest } = f;
                  return rest;
                });
                if (sort?.key === k) setSort(null);
              }
              setHidden(next);
            }}
          />
        )}
        <ExportMenu
          onExport={exportCsv}
          extra={dedupe ? [{ label: t("As CSV with all duplicates"), title: t("Every duplicate as its own row"), onSelect: exportAll }] : undefined}
        />
        <MoreMenu
          entries={[
            { kind: "heading", label: t("Show") },
            { kind: "item", label: t("Only with conversion error"), checked: errorsOnly, title: t("Records whose fields were not converted cleanly"), onSelect: () => setErrorsOnly(!errorsOnly) },
            { kind: "item", label: t("Deleted only"), checked: deletedMode === "only", title: t("Records that only exist in an earlier state of the source (e.g. in the SQLite WAL)."), onSelect: () => setDeletedMode(deletedMode === "only" ? "all" : "only") },
            { kind: "item", label: t("Hide deleted"), checked: deletedMode === "exclude", onSelect: () => setDeletedMode(deletedMode === "exclude" ? "all" : "exclude") },
            {
              kind: "item",
              label: t("Show all duplicates"),
              checked: !dedupe,
              title: t("By default each file is listed once per collection (same content hash, any path) and every other record once per identical content; the rest open below the row. Chat messages only count as duplicates with the same conversation, sender, time and text."),
              onSelect: () => setDedupe(!dedupe)
            },
            {
              kind: "item",
              label: t("Each file once"),
              checked: fileOnce,
              title: t("A search across all categories lists each file once, although several records describe it (medium, recycle bin, timestamps …). Applies to searches."),
              onSelect: () => setFileOnce(!fileOnce)
            },
            blurEntry,
            ...(isGallery
              ? ([
                  { kind: "item", label: t("Videos as filmstrip"), checked: filmstrip, title: t("Shows videos with five stills when the gallery contains only videos"), onSelect: () => setFilmstrip(!filmstrip) },
                  { kind: "heading", label: t("Stack identical files") },
                  ...(
                    [
                      ["none", t("Do not stack")],
                      ["identical", t("Identical files")],
                      ["strict", t("Near-identical – strict")],
                      ["normal", t("Near-identical – normal")]
                    ] as Array<[StackMode, string]>
                  ).map(([m, label]) => ({
                    kind: "item" as const,
                    label,
                    checked: stack === m,
                    title: m === "strict" || m === "normal" ? t("Near-identical images are not identical evidence: their count carries a “≈”, the copies list shows the distance.") : undefined,
                    onSelect: () => setStack(m)
                  }))
                ] as MenuEntry[])
              : []),
            { kind: "heading", label: t("Columns") },
            { kind: "item", label: t("Reset columns"), disabled: hidden.size === 0, onSelect: () => setHidden(new Set()) }
          ]}
        />
      </WorkspaceToolbar>
      {allHits ? (
        <div className="selection-bar" role="toolbar" aria-label={t("Selection")}>
          <span className="selection-bar__count">{t("All {n} hits", { n: totalText })}</span>
          <button type="button" className="st-btn" onClick={(e) => setAllHitsDialog({ on: true, anchor: e.currentTarget.getBoundingClientRect() })}>
            <TagIcon />
            {t("Tag all {n} hits …", { n: totalText })}
          </button>
          <button type="button" className="st-btn" onClick={(e) => setAllHitsDialog({ on: false, anchor: e.currentTarget.getBoundingClientRect() })}>
            {t("Remove tag from all {n} hits …", { n: totalText })}
          </button>
          <span className="selection-bar__space" />
          <button type="button" className="st-link" onClick={() => setAllHits(false)}>
            {t("Clear selection")}
          </button>
        </div>
      ) : null}
      {allHits && allHitsDialog ? <QueryTagDialog key={String(allHitsDialog.on)} query={query} on={allHitsDialog.on} shown={totalText} anchor={allHitsDialog.anchor} onClose={() => setAllHitsDialog(null)} /> : null}
      {!allHits && (checked.size || selecting) ? (
        <div className="selection-bar" role="toolbar" aria-label={t("Selection")} aria-busy={selecting > 0}>
          <span className="selection-bar__count" title={t("Ctrl-click a row to add or remove it, Shift-click to select a range")}>
            {t("{n} selected", { n: formatCount(checked.size) })}
            {selecting ? ` · ${t("Selecting {n} rows …", { n: formatCount(selecting) })}` : null}
          </span>
          {readOnly ? null : (
            <>
              <button type="button" className="st-btn" onClick={(e) => tagChecked(e.currentTarget)}>
                <TagIcon />
                {t("Tag …")}
              </button>
              <button type="button" className="st-btn" onClick={(e) => commentChecked(e.currentTarget)}>
                <CommentIcon />
                {t("Comment …")}
              </button>
            </>
          )}
          <button type="button" className="st-btn" title={t("Only the selected rows, with the columns of the table")} onClick={exportChecked}>
            {t("Export as CSV")}
          </button>
          <span className="selection-bar__space" />
          <button type="button" className="st-link" onClick={() => setChecked(new Map())}>
            {t("Clear selection")}
          </button>
        </div>
      ) : null}
      <div className="analysis-stage wb-stage">
        <div className="wb-stage__main" data-stale={stale ? "true" : undefined}>
          {isGallery ? <Busy variant="overlay" active={loading} /> : null}
          {rv.error && !loading ? <LoadError message={rv.error} onRetry={rv.retry} /> : null}
          {isGallery ? (
            <Gallery
              source={rv}
              loading={loading}
              selected={selected}
              selectedIndex={index}
              onSelect={select}
              checked={checked}
              onCheckRange={checkRange}
              jump={jump}
              field={galleryField}
              size={thumbSize}
              stack={stack}
              filmstrip={filmstrip}
              query={query}
              onContext={openMenu}
              onCheck={updateChecked}
              empty={noHits}
            />
          ) : (
            <DataTable
              rows={NO_ROWS}
              total={shown.count}
              source={shown}
              scrollKey={rv.queryKey}
              selectedIndex={index >= 0 ? index : null}
              selectedGap={at.gap}
              jump={jump}
              onCheckRange={checkRange}
              allSelected={allHits}
              noHits={noHits}
              loading={loading}
              columns={tableColumns}
              rowKey={(r) => String(r.id)}
              rowMark={(r) => {
                const m = deletedRowMark(r);
                return parentOf.has(r.id) ? { ...m, title: m?.title ?? t("Duplicate of the row above"), className: "table-row--duplicate" } : m;
              }}
              onRowContextMenu={openMenu}
              selectedKey={selected === null ? null : String(selected)}
              onSelect={(r, at) => select(r, at)}
              sort={sort}
              onSort={setSort}
              filters={filters}
              onFilter={(k, v) => setFilters((f) => ({ ...f, [k]: v }))}
              showFilters={showFilters}
              filterValues={filterValues}
              selectable
              checked={checked}
              onCheck={updateChecked}
              annotations={{
                tagCount: (r) => r.tags.length,
                tags: (r) => r.tags.flatMap((id) => tagMarks.get(id) ?? []),
                commentCount: (r) => r.comments,
                onTag: (r, el) => setAnnotating({ kind: "tag", targets: [recordTarget(r)], anchor: el.getBoundingClientRect(), currentTags: r.tags, duplicates: hiddenDuplicates(r) }),
                onAnnotationFilter: (el) => setAnnotationFilter({ anchor: el.getBoundingClientRect() })
              }}
            />
          )}
        </div>
      </div>
      {status}
      {annotationFilter ? (
        <Popover anchor={annotationFilter.anchor} className="annotation-filter-popover workspace-toolbar__popover toolbar-panel" width={300} label={t("Tag and comment filter")} role="dialog" onClose={() => setAnnotationFilter(null)}>
          <TagFilterControl onDone={() => setAnnotationFilter(null)} />
          <hr className="annotation-filter__divider" />
          <CommentFilterControl onDone={() => setAnnotationFilter(null)} />
        </Popover>
      ) : null}
    </>
  );

  // In the gallery the selection shows the medium, not the map (photos with GPS in "Media").
  if (isMap && !isGallery) {
    return (
      <ViewerLayout
        main={main}
        width={640}
        viewer={<MapPanel query={{ ...query, sort: undefined, hasMedia: undefined }} selected={selected} onSelect={selectFromMap} onCollapse={() => setCollapsed(true)} />}
        collapsed={collapsed}
        onCollapsed={setCollapsed}
        tableCollapsed={tableCollapsed}
        onTableCollapsed={setTableCollapsed}
      />
    );
  }

  const viewer =
    selected !== null ? (
      <ListRecordViewer
        id={selected}
        row={index >= 0 ? list.at(index) : undefined}
        onPrev={at.prev >= 0 ? () => selectAt(at.prev) : undefined}
        onNext={at.next >= 0 ? () => selectAt(at.next) : undefined}
        onCollapse={() => (setCollapsed(true), setUrlRecord(null))}
        position={index >= 0 ? { index: index + 1, total: list.count } : undefined}
      />
    ) : null;

  return <ViewerLayout main={main} viewer={viewer} collapsed={collapsed || selected === null} empty={selected === null} onCollapsed={(c) => setCollapsed(c)} />;
}
