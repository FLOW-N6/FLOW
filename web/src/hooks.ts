import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { dateFilter } from "./format";
import { api, type ArtifactDetail, type ArtifactRow, type ColumnValues, type MediaRef, type Page, type Query } from "./adapter";
import { useApp } from "./state";

const PAGE = 200;
/** Server cap of `limit` (query::paging). */
const MAX_RELOAD = 5000;

/** Abort by a newer query: not an error for the UI. */
export const isAbort = (e: unknown) => e instanceof DOMException && e.name === "AbortError";

/** Load page by page; a new query resets the list. The first page stays available as `first`
 *  (extra fields such as the histogram). A new query aborts running ones (the server then stops
 *  them too); late responses of an old query are discarded. Follow-up pages do not count
 *  again (`includeTotal=0`), nor does reloading the same query after a tag or comment change
 *  that cannot change the count (`countVersion` unchanged): only the rows are fetched again. */
export function usePaged<R, P extends Page<R> = Page<R>>(fetchPage: (q: Query, signal?: AbortSignal) => Promise<P>, query: Query, version: number, pageSize = PAGE, opts: PagedOptions = {}) {
  const keepStale = opts.keepStale ?? false;
  /** `opts.layout` of the rows shown: stale rows stay only under the same layout (columns). */
  const shownLayout = useRef(opts.layout);
  const { toast, countVersion } = useApp();
  const [rows, setRows] = useState<R[]>([]);
  const [total, setTotal] = useState(0);
  const [first, setFirst] = useState<P | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Bumped by `retry()` after a failed first page: runs the query again. */
  const [attempt, setAttempt] = useState(0);
  /** The rows shown belong to the previous query (`keepStale`) while the new one loads. */
  const [stale, setStale] = useState(false);
  const key = JSON.stringify(query);
  const previousQuery = useRef(key);
  const loadingMore = useRef(false);
  const hasMore = useRef(true);
  /** Increases with every new query; responses with an older generation no longer apply. */
  const generation = useRef(0);
  /** Aborts all requests of the running query (first page and follow-up pages). */
  const abort = useRef<AbortController | null>(null);
  /** Rows loaded so far (for a reload after annotation changes). */
  const loaded = useRef(0);
  loaded.current = rows.length;
  /** Total of the shown list and for which query and `countVersion` it was counted. */
  const totalRef = useRef(0);
  totalRef.current = total;
  const counted = useRef<{ key: string; version: number } | null>(null);

  // Layout effect: the request leaves right after the commit, not only after the browser has laid
  // out and painted the page (Preact runs plain effects after the paint; on the first render of a
  // case that is a few hundred milliseconds).
  useLayoutEffect(() => {
    const gen = ++generation.current;
    const ac = new AbortController();
    abort.current = ac;
    loadingMore.current = false;
    hasMore.current = true;
    setLoading(true);
    setError(null);
    // With filters, do not show/load old hits. Pure annotation changes, on the other hand,
    // keep the rows and reload as many as were loaded (up to the server cap), so that the
    // scroll position is preserved: only the first page would shrink the table under the user.
    let limit = pageSize;
    /** Rows to have again after a reload; more than one request holds when the user scrolled far. */
    let want = 0;
    if (previousQuery.current !== key) {
      previousQuery.current = key;
      const clear = () => {
        setRows([]);
        setTotal(0);
        setFirst(null);
      };
      // Most answers take a few milliseconds: emptying the table at once would flash an empty
      // table for every click. With `keepStale` the previous rows stay until the answer arrives,
      // marked as `stale` (the table dims them and takes no clicks on them; the loading indicator
      // shows after BUSY_DELAY), so a slow sort does not leave an empty table either.
      if (keepStale && shownLayout.current === opts.layout) setStale(true);
      else {
        clear();
        setStale(false);
      }
      shownLayout.current = opts.layout;
    } else {
      want = loaded.current;
      limit = Math.min(MAX_RELOAD, Math.max(pageSize, Math.ceil(want / pageSize) * pageSize));
    }
    const recount = counted.current?.key !== key || counted.current.version !== countVersion;
    fetchPage({ ...query, offset: 0, limit, ...(recount ? {} : { includeTotal: 0 }) }, ac.signal)
      .then(async (r) => {
        const out = [...r.rows];
        let more = r.hasMore !== false && r.rows.length === limit;
        while (more && out.length < want && gen === generation.current) {
          const p = await fetchPage({ ...query, offset: out.length, limit: Math.min(MAX_RELOAD, want - out.length), includeTotal: 0 }, ac.signal);
          for (const x of p.rows) out.push(x);
          more = p.rows.length > 0 && p.hasMore !== false;
        }
        return out.length === r.rows.length ? r : { ...r, rows: out, hasMore: more };
      })
      .then((r) => {
        if (gen !== generation.current) return;
        setStale(false);
        setRows(r.rows);
        if (recount || r.total >= 0) {
          setTotal(r.total);
          setFirst(r);
          counted.current = { key, version: countVersion };
        } else setFirst({ ...r, total: totalRef.current });
        hasMore.current = r.rows.length > 0 && r.hasMore !== false;
      })
      .catch((e: Error) => {
        if (gen !== generation.current || isAbort(e)) return;
        setStale(false);
        counted.current = null;
        setRows([]);
        setTotal(0);
        setFirst(null);
        setError(e.message);
        toast(e.message);
      })
      .finally(() => gen === generation.current && setLoading(false));
    return () => {
      // Discard responses of this query after the change, abort running requests.
      if (generation.current === gen) generation.current++;
      ac.abort();
    };
    // `key` summarizes the query.
  }, [key, version, pageSize, countVersion, attempt]);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  const loadMore = useCallback(() => {
    if (loadingMore.current || loading || !hasMore.current || rows.length >= total) return;
    const gen = generation.current;
    loadingMore.current = true;
    fetchPage({ ...JSON.parse(key), offset: rows.length, limit: pageSize, includeTotal: 0 }, abort.current?.signal)
      .then((r) => {
        if (gen !== generation.current) return;
        hasMore.current = r.rows.length > 0 && r.hasMore !== false;
        setRows((prev) => [...prev, ...r.rows]);
      })
      .catch((e: Error) => gen === generation.current && !isAbort(e) && toast(e.message))
      .finally(() => {
        if (gen === generation.current) loadingMore.current = false;
      });
  }, [key, rows.length, total, loading, pageSize]);

  // `error`: the first page failed – no rows and no total are known (show it, not "0 of 0").
  return { rows, total, loading, loadMore, error, retry, first, stale };
}

/** `keepStale`: on a new query the previous rows stay shown, dimmed (`stale`), until the answer
 *  arrives (no empty flash for fast answers, no empty table for slow ones). The table should then be scrolled to
 *  the top on a new query itself (DataTable `scrollKey`); otherwise the browser does it by emptying it. */
export type PagedOptions = {
  keepStale?: boolean;
  /** Key of what the rows are drawn with (e.g. the columns of the selection): when it changes, the
   *  previous rows are dropped at once, as they would not fit the new columns. */
  layout?: string;
};

const fetchRecords = (q: Query, signal?: AbortSignal) => api.artifacts(q, signal);
export const useRecords = (query: Query, version: number, opts?: PagedOptions) => usePaged<ArtifactRow>(fetchRecords, query, version, PAGE, opts);
export const useEvents = (query: Query, version: number) => usePaged<ArtifactRow>((q, signal) => api.events(q, signal), query, version);

/** Histogram whose far outliers were cut off: `before`/`after` count the records not drawn. */
export { histogramOutliers, type TrimmedHistogram } from "./outliers";
import type { TrimmedHistogram } from "./outliers";

/**
 * Time course of a query. With `trim`, far outliers are not drawn: the adapter computes the histogram
 * again for the range of the rest (at most three rounds, `trimHistogram`), so its bars keep their
 * resolution.
 */
export function useHistogram(query: Query, version: number, trim = false) {
  const [hist, setHist] = useState<TrimmedHistogram | null>(null);
  const key = JSON.stringify(query);
  // Layout effect, as in `usePaged`: the request starts before the paint.
  useLayoutEffect(() => {
    let alive = true;
    const ac = new AbortController();
    const load = async () => {
      // `trim`: the adapter cuts the outliers off (up to three rounds) in one request.
      const h: TrimmedHistogram = await api.histogram(trim ? { ...query, buckets: 60, trim: 1 } : query, ac.signal);
      if (alive) setHist(h.before || h.after ? h : { min: h.min, max: h.max, counts: h.counts });
    };
    // If the query fails, the histogram of the previous selection must not stay.
    load().catch((e: unknown) => alive && !isAbort(e) && setHist(null));
    return () => {
      alive = false;
      ac.abort();
    };
  }, [key, version, trim]);
  return hist;
}

/**
 * Values of the columns for the column filters that offer a choice: one request per column, one
 * after the other, only while the filter row is shown. Each request leaves out the filter on its
 * own column. A column missing in the result (or null) keeps its text field.
 */
export function useColumnValues(query: Query, keys: string[], enabled: boolean, version: number) {
  const [values, setValues] = useState<Record<string, ColumnValues["values"]>>({});
  const queryKey = JSON.stringify(query);
  const list = keys.join("\n");
  useEffect(() => {
    if (!enabled || !keys.length) return;
    let alive = true;
    const ac = new AbortController();
    void (async () => {
      const out: Record<string, ColumnValues["values"]> = {};
      for (const key of keys) {
        try {
          const { [`f.${key}`]: _own, sort: _sort, ...rest } = query;
          out[key] = (await api.values({ ...rest, column: key }, ac.signal)).values;
        } catch (e) {
          if (isAbort(e)) return;
          out[key] = null;
        }
        if (!alive) return;
        setValues({ ...out });
      }
    })();
    return () => {
      alive = false;
      ac.abort();
    };
  }, [queryKey, list, enabled, version]);
  return enabled ? values : {};
}

/** Column filters as query parameters "f.<column>". */
export function columnFilterQuery(filters: Record<string, string>, dateKeys: Set<string> = new Set()): Query {
  const q: Query = {};
  for (const [k, v] of Object.entries(filters)) {
    if (!v.trim()) continue;
    // Time columns only as a range: text that is not a date would be ignored by the server (or
    // searched as text) while the list looks filtered.
    if (dateKeys.has(k)) {
      const r = dateFilter(v);
      if (r) q[`f.${k}`] = r;
    } else q[`f.${k}`] = v.trim();
  }
  return q;
}

/** Thumbnail URL of a medium (asynchronous, a blob: URL in the export). */
export function useThumb(m: MediaRef | null | undefined) {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    setUrl(null);
    const pending = m ? api.thumbUrl(m) : null;
    pending?.then((u) => alive && setUrl(u)).catch(() => undefined);
    return () => {
      alive = false;
      // In the HTML export, release the blob: URL (only if it was actually delivered).
      if (m) void pending?.then(() => api.releaseThumb?.(m), () => undefined);
    };
  }, [m?.sha256]);
  return url;
}

// ------------------------------------------------------------------ record detail cache

/**
 * Record details (`api.artifact`) of the last opened and prefetched records. A click on a row, or an
 * arrow-key step to a neighbour that was prefetched, then shows the detail without a round trip.
 * Keyed by ID; emptied when the annotation version changes (tags, comments and list hits are part of
 * the detail). Requests nobody waits for any more are aborted (a held arrow key does not queue up
 * one request per row passed).
 */
type DetailEntry = { promise: Promise<ArtifactDetail>; value?: ArtifactDetail; ac: AbortController; users: number; prefetch: boolean };
const DETAIL_CACHE_SIZE = 64;
const details = new Map<number, DetailEntry>();
let detailVersion: number | null = null;

function detailEntry(id: number, version: number, prefetch: boolean): DetailEntry {
  if (detailVersion !== version) {
    for (const e of details.values()) if (!e.value) e.ac.abort();
    details.clear();
    detailVersion = version;
  }
  let e = details.get(id);
  if (e) {
    // Most recently used last (Map keeps insertion order).
    details.delete(id);
    details.set(id, e);
    if (!prefetch) e.prefetch = false;
    return e;
  }
  const ac = new AbortController();
  const entry: DetailEntry = { promise: api.artifact(id, ac.signal), ac, users: 0, prefetch };
  entry.promise.then(
    (v) => {
      entry.value = v;
    },
    () => {
      // Failed or aborted: the next request tries again.
      if (details.get(id) === entry) details.delete(id);
    }
  );
  details.set(id, entry);
  // Evict the least recently used finished entries beyond the limit.
  for (const [k, old] of details) {
    if (details.size <= DETAIL_CACHE_SIZE) break;
    if (old.users === 0 && old.value) details.delete(k);
  }
  return entry;
}

/** The detail of a record when it is already loaded (for the first render, without a spinner). */
export function cachedDetail(id: number, version: number): ArtifactDetail | undefined {
  return detailVersion === version ? details.get(id)?.value : undefined;
}

/** Load the details of these records in the background (neighbours of the selection). */
export function prefetchDetails(ids: Array<number | undefined>, version: number) {
  if (api.mode !== "server") return;
  for (const id of ids) if (id !== undefined) detailEntry(id, version, true).promise.catch(() => undefined);
}

/** Detail of a record via the cache; `release` when it is no longer wanted (aborts an unfinished
 *  request that no one else waits for). */
export function loadDetail(id: number, version: number): { promise: Promise<ArtifactDetail>; release: () => void } {
  const e = detailEntry(id, version, false);
  e.users += 1;
  let released = false;
  return {
    promise: e.promise,
    release: () => {
      if (released) return;
      released = true;
      e.users -= 1;
      if (e.users === 0 && !e.value && !e.prefetch) {
        e.ac.abort();
        if (details.get(id) === e) details.delete(id);
      }
    }
  };
}
